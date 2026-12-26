//! The command lock file: the normalized definitions of a bot's commands,
//! kept in the repository so that changes to them are reviewed.
//!
//! Users notice command changes: a renamed option breaks their saved
//! shortcuts and the commands cached by their client. [`render`] turns the
//! registered commands into a stable text (usually saved as
//! `commands.lock`), and [`compare`] classifies what changed between a
//! saved lock and the current commands:
//!
//! - **breaking** for users: a removed or renamed command or option, an
//!   option whose type changed, an optional option that became required, a
//!   new required option, a removed choice value, an option that accepts
//!   less than before (tighter limits, fewer channel or file types, or
//!   only choices where any value was accepted);
//! - **additions**: a new command, a new optional option, a new choice;
//! - **settings**: default permissions, contexts, installation types,
//!   `nsfw` or the entry point handler changed, a required option became
//!   optional, an option accepts more than before, or its autocomplete was
//!   turned on or off;
//! - **cosmetic**: the text of choices, the order of options or choices, or
//!   (when nothing else about the command changed) its descriptions or
//!   translations.
//!
//! Every difference is in one of the classes: a [`LockDiff`] is empty only
//! when the lock matches the commands.
//!
//! A test that fails while the lock is out of date (and rewrites it on
//! request) is provided by `rda-test`.
//!
//! # Examples
//!
//! ```
//! use rda_model::command::{CommandOption, CommandSpec, OptionKind};
//! use rda_model::command_lock::{compare, render};
//!
//! let before = [CommandSpec::slash("roll", "Roll a die")];
//! let lock = render(&before);
//!
//! let after = [CommandSpec::slash("roll", "Roll a die")
//!     .option(CommandOption::new(OptionKind::Integer, "sides", "Number of sides").required())];
//! let diff = compare(&lock, &after).unwrap();
//! assert_eq!(diff.breaking, ["/roll: new required option `sides`"]);
//! ```

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

use crate::command::{CommandSpec, NormalizedCommand};

/// The keys that only carry text shown to users.
const COSMETIC_KEYS: [&str; 3] = [
    "description",
    "description_localizations",
    "name_localizations",
];

/// Renders `specs` as the content of a command lock file: a JSON array of
/// the normalized commands, ordered by type and name, with sorted keys and
/// one value per line, ending in a newline. The output depends only on
/// the definitions, not on registration order.
pub fn render(specs: &[CommandSpec]) -> String {
    let commands: Vec<NormalizedCommand> = specs.iter().map(CommandSpec::normalized).collect();
    render_normalized(&commands)
}

/// [`render`] for commands that are already normalized, such as the
/// commands of a bot's exported manifest.
pub fn render_normalized(commands: &[NormalizedCommand]) -> String {
    let mut text =
        serde_json::to_string_pretty(&sorted(commands)).unwrap_or_else(|_| String::from("[]"));
    text.push('\n');
    text
}

/// The commands' JSON in lock order: by type and name, and stable, so
/// commands with the same key keep their order.
fn sorted(commands: &[NormalizedCommand]) -> Vec<&Value> {
    let mut commands: Vec<&Value> = commands.iter().map(NormalizedCommand::as_value).collect();
    commands.sort_by(|a, b| key(a).cmp(&key(b)));
    commands
}

/// How the current commands differ from a saved lock; see the
/// [module documentation](self) for the classes. Each entry is a short
/// English sentence naming the command (`/name`, or the menu name) and
/// what changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct LockDiff {
    /// Changes that break what users saved or know.
    pub breaking: Vec<String>,
    /// New commands, options and choices.
    pub additions: Vec<String>,
    /// Changed permissions, contexts, installation types, `nsfw` or
    /// entry point handler, and options that accept more than before.
    pub settings: Vec<String>,
    /// Changed texts and order: descriptions, translations, the names of
    /// choices, and the order of options and choices.
    pub cosmetic: Vec<String>,
}

impl LockDiff {
    /// Whether the lock matches the commands.
    pub fn is_empty(&self) -> bool {
        self.breaking.is_empty()
            && self.additions.is_empty()
            && self.settings.is_empty()
            && self.cosmetic.is_empty()
    }

    /// How many entries all classes have together.
    fn len(&self) -> usize {
        self.breaking.len() + self.additions.len() + self.settings.len() + self.cosmetic.len()
    }
}

impl fmt::Display for LockDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let groups = [
            ("Breaking for users", &self.breaking),
            ("Additions", &self.additions),
            ("Settings", &self.settings),
            ("Cosmetic", &self.cosmetic),
        ];
        for (title, entries) in groups {
            if entries.is_empty() {
                continue;
            }
            writeln!(f, "{title}:")?;
            for entry in entries {
                writeln!(f, "  - {entry}")?;
            }
        }
        Ok(())
    }
}

/// A saved lock that is not a JSON array of command objects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockError;

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the command lock is not a JSON array of commands; regenerate it")
    }
}

impl std::error::Error for LockError {}

/// Compares a saved lock (the text [`render`] produced earlier) with the
/// current `specs` and classifies every difference.
///
/// # Errors
///
/// [`LockError`] when `lock` is not a JSON array of command objects.
pub fn compare(lock: &str, specs: &[CommandSpec]) -> Result<LockDiff, LockError> {
    let commands: Vec<NormalizedCommand> = specs.iter().map(CommandSpec::normalized).collect();
    compare_normalized(lock, &commands)
}

/// [`compare`] for commands that are already normalized, such as the
/// commands of a bot's exported manifest.
///
/// # Errors
///
/// [`LockError`] when `lock` is not a JSON array of command objects.
pub fn compare_normalized(
    lock: &str,
    commands: &[NormalizedCommand],
) -> Result<LockDiff, LockError> {
    let saved = read_lock(lock, &sorted(commands))?;
    Ok(diff(saved.iter().map(Saved::value), commands))
}

/// How `commands` differ from the `saved` commands of a lock.
fn diff<'a>(saved: impl Iterator<Item = &'a Value>, commands: &'a [NormalizedCommand]) -> LockDiff {
    // Both sides are borrowed: the commands are only read, never copied.
    let old: BTreeMap<(u64, &str), &Value> = saved
        .filter(|value| value.is_object())
        .map(|value| (key(value), value))
        .collect();
    let new: BTreeMap<(u64, &str), &Value> = commands
        .iter()
        .map(|command| (key(command.as_value()), command.as_value()))
        .collect();

    let mut diff = LockDiff::default();
    for (key, before) in &old {
        match new.get(key) {
            None => diff
                .breaking
                .push(format!("{}: command removed or renamed", label(key))),
            // Equal commands (the common case) need no label; a command
            // read as exactly its current JSON is that JSON.
            Some(after) if std::ptr::eq(*before, *after) || before == after => {}
            Some(after) => compare_command(&label(key), before, after, &mut diff),
        }
    }
    for key in new.keys().filter(|key| !old.contains_key(key)) {
        diff.additions.push(format!("{}: new command", label(key)));
    }
    diff
}

/// A command of a saved lock.
enum Saved<'a> {
    /// Text that is exactly a current command's JSON: borrowed instead
    /// of parsed again.
    Same(&'a Value),
    /// Parsed from the lock.
    Parsed(Value),
}

impl Saved<'_> {
    fn value(&self) -> &Value {
        match self {
            Self::Same(value) => value,
            Self::Parsed(value) => value,
        }
    }
}

/// The commands of `lock`, given the current commands in lock order.
///
/// The lock's array is read element by element ([`read_elements`]);
/// anything that reader does not handle is parsed as a whole, which also
/// decides whether the lock is valid at all.
fn read_lock<'a>(lock: &str, sorted: &[&'a Value]) -> Result<Vec<Saved<'a>>, LockError> {
    if let Some(saved) = read_elements(lock, sorted) {
        return Ok(saved);
    }
    match serde_json::from_str::<Value>(lock) {
        Ok(Value::Array(saved)) => Ok(saved.into_iter().map(Saved::Parsed).collect()),
        _ => Err(LockError),
    }
}

/// Reads the JSON array `lock` element by element, or returns `None`.
///
/// An element whose text is a current command's JSON exactly (checked by
/// [`Json::matches`], without building anything) is that command's JSON
/// and is borrowed; usually most commands are unchanged, and the lock
/// lists them in the same order. Any other element is parsed on its own,
/// as the whole array's parse would parse it.
fn read_elements<'a>(lock: &str, sorted: &[&'a Value]) -> Option<Vec<Saved<'a>>> {
    let mut json = Json { text: lock, at: 0 };
    if !json.eat(b'[') {
        return None;
    }
    let mut saved = Vec::with_capacity(sorted.len());
    if json.eat(b']') {
        return json.at_end().then_some(saved);
    }
    // The current command expected at this place of the lock.
    let mut next = 0;
    loop {
        let start = json.at;
        if let Some(&current) = sorted.get(next)
            && json.matches(current)
        {
            saved.push(Saved::Same(current));
            next += 1;
        } else {
            json.at = start;
            let value = json.parse()?;
            if value.is_object() {
                // Skip the current commands the lock does not have up to
                // this one, and this one if it changed.
                let wanted = key(&value);
                while sorted
                    .get(next)
                    .is_some_and(|&current| key(current) < wanted)
                {
                    next += 1;
                }
                if sorted
                    .get(next)
                    .is_some_and(|&current| key(current) == wanted)
                {
                    next += 1;
                }
            }
            saved.push(Saved::Parsed(value));
        }
        if json.eat(b']') {
            return json.at_end().then_some(saved);
        }
        if !json.eat(b',') {
            return None;
        }
    }
}

/// A position in a JSON text, for [`read_elements`].
struct Json<'a> {
    text: &'a str,
    at: usize,
}

impl Json<'_> {
    /// Skips JSON whitespace.
    fn skip_whitespace(&mut self) {
        while matches!(
            self.text.as_bytes().get(self.at),
            Some(b' ' | b'\n' | b'\r' | b'\t')
        ) {
            self.at += 1;
        }
    }

    /// Reads `byte` after optional whitespace.
    fn eat(&mut self, byte: u8) -> bool {
        self.skip_whitespace();
        let found = self.text.as_bytes().get(self.at) == Some(&byte);
        self.at += usize::from(found);
        found
    }

    /// Reads `token` after optional whitespace.
    fn eat_all(&mut self, token: &str) -> bool {
        self.skip_whitespace();
        let found = self
            .text
            .get(self.at..)
            .is_some_and(|rest| rest.starts_with(token));
        if found {
            self.at += token.len();
        }
        found
    }

    /// Whether only whitespace is left.
    fn at_end(&mut self) -> bool {
        self.skip_whitespace();
        self.at == self.text.len()
    }

    /// Parses one JSON value, as `serde_json` parses it inside an array.
    fn parse(&mut self) -> Option<Value> {
        let mut values = serde_json::Deserializer::from_str(&self.text[self.at..]).into_iter();
        let value = values.next()?.ok()?;
        self.at += values.byte_offset();
        Some(value)
    }

    /// Reads one JSON value if it is exactly `value`, so that parsing it
    /// would give `value`. Conservative: text it is not sure about, such
    /// as escapes in strings, fractions and exponents, or keys in another
    /// order than the map's, counts as a mismatch, and the caller parses
    /// that text instead. After a mismatch the position is unspecified.
    fn matches(&mut self, value: &Value) -> bool {
        match value {
            Value::Null => self.eat_all("null"),
            Value::Bool(true) => self.eat_all("true"),
            Value::Bool(false) => self.eat_all("false"),
            Value::Number(number) => self.integer(number),
            Value::String(text) => self.string(text),
            Value::Array(items) => {
                self.eat(b'[')
                    && items
                        .iter()
                        .enumerate()
                        .all(|(index, item)| (index == 0 || self.eat(b',')) && self.matches(item))
                    && self.eat(b']')
            }
            Value::Object(object) => {
                self.eat(b'{')
                    && object.iter().enumerate().all(|(index, (key, item))| {
                        (index == 0 || self.eat(b','))
                            && self.string(key)
                            && self.eat(b':')
                            && self.matches(item)
                    })
                    && self.eat(b'}')
            }
        }
    }

    /// Reads a string token that holds `expected` without escapes.
    fn string(&mut self, expected: &str) -> bool {
        // Such text needs escapes in JSON; leave it to the parser.
        if expected
            .bytes()
            .any(|byte| byte < 0x20 || byte == b'"' || byte == b'\\')
        {
            return false;
        }
        if !self.eat(b'"') {
            return false;
        }
        let end = self.at + expected.len();
        let found = self.text.as_bytes().get(self.at..end) == Some(expected.as_bytes())
            && self.text.as_bytes().get(end) == Some(&b'"');
        if found {
            self.at = end + 1;
        }
        found
    }

    /// Reads an integer token equal to `expected`, which must be an
    /// integer itself.
    fn integer(&mut self, expected: &serde_json::Number) -> bool {
        self.skip_whitespace();
        let rest = self.text.as_bytes().get(self.at..).unwrap_or_default();
        let negative = rest.first() == Some(&b'-');
        let digits = rest[usize::from(negative)..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let length = usize::from(negative) + digits;
        let token = self.text.get(self.at..self.at + length).unwrap_or_default();
        self.at += length;
        // A leading zero, `-0`, a fraction or an exponent: not an integer
        // token `serde_json` writes.
        let plain = digits > 0
            && !(digits > 1 && rest[usize::from(negative)] == b'0')
            && token != "-0"
            && !matches!(rest.get(length), Some(b'.' | b'e' | b'E'));
        plain
            && if negative {
                expected
                    .as_i64()
                    .is_some_and(|number| number < 0 && token.parse() == Ok(number))
            } else {
                expected
                    .as_u64()
                    .is_some_and(|number| token.parse() == Ok(number))
            }
    }
}

/// A command's identity: its type and name.
fn key(command: &Value) -> (u64, &str) {
    let kind = command.get("type").and_then(Value::as_u64).unwrap_or(1);
    let name = command
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    (kind, name)
}

/// How a command is named in messages: `/name` for slash commands.
fn label((kind, name): &(u64, &str)) -> String {
    if *kind == 1 {
        format!("/{name}")
    } else {
        format!("`{name}`")
    }
}

fn compare_command(label: &str, before: &Value, after: &Value, diff: &mut LockDiff) {
    if before == after {
        return;
    }
    let known = diff.len();
    compare_options(label, options(before), options(after), diff);
    for field in [
        "default_member_permissions",
        "contexts",
        "integration_types",
        "nsfw",
        "handler",
    ] {
        if before.get(field) != after.get(field) {
            diff.settings.push(format!("{label}: `{field}` changed"));
        }
    }
    if equal_without_cosmetic(before, after) {
        diff.cosmetic
            .push(format!("{label}: descriptions or translations changed"));
    } else if diff.len() == known {
        // A lock written by hand or by another version can differ in ways
        // the checks above do not know; it still does not match.
        diff.settings.push(format!("{label}: changed"));
    }
}

fn compare_options<'a>(label: &str, before: &'a [Value], after: &'a [Value], diff: &mut LockDiff) {
    let name = |option: &'a Value| {
        option
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
    };
    let required = |option: &Value| option.get("required").and_then(Value::as_bool) == Some(true);
    let new: BTreeMap<&str, &Value> = after.iter().map(|option| (name(option), option)).collect();
    for old in before {
        let option = name(old);
        let Some(current) = new.get(option) else {
            diff.breaking
                .push(format!("{label}: option `{option}` removed or renamed"));
            continue;
        };
        if old.get("type") != current.get("type") {
            diff.breaking
                .push(format!("{label}: option `{option}` changed its type"));
            continue;
        }
        if !required(old) && required(current) {
            diff.breaking
                .push(format!("{label}: option `{option}` became required"));
        } else if required(old) && !required(current) {
            diff.settings
                .push(format!("{label}: option `{option}` became optional"));
        }
        compare_limits(label, option, old, current, diff);
        compare_choices(label, option, old, current, diff);
        let has_nested = |value: &Value| value.get("options").and_then(Value::as_array).is_some();
        if has_nested(old) || has_nested(current) {
            compare_options(
                &format!("{label} {option}"),
                options(old),
                options(current),
                diff,
            );
        }
    }
    let old_names: Vec<&str> = before.iter().map(name).collect();
    for current in after {
        let option = name(current);
        if old_names.contains(&option) {
            continue;
        }
        if required(current) {
            diff.breaking
                .push(format!("{label}: new required option `{option}`"));
        } else {
            diff.additions
                .push(format!("{label}: new option `{option}`"));
        }
    }
    let kept = |all: &'a [Value], other: &[Value]| -> Vec<&'a str> {
        let others: Vec<&Value> = other
            .iter()
            .filter_map(|option| option.get("name"))
            .collect();
        all.iter()
            .filter(|option| {
                option
                    .get("name")
                    .is_some_and(|name| others.contains(&name))
            })
            .map(name)
            .collect()
    };
    if kept(before, after) != kept(after, before) {
        diff.cosmetic
            .push(format!("{label}: the order of the options changed"));
    }
}

/// What an option accepts: its bounds, its channel and file types, and
/// whether it completes what the user types.
fn compare_limits(label: &str, option: &str, before: &Value, after: &Value, diff: &mut LockDiff) {
    let number = |value: &Value, field: &str| value.get(field).and_then(Value::as_f64);
    for (field, is_lower_bound) in [
        ("min_value", true),
        ("max_value", false),
        ("min_length", true),
        ("max_length", false),
    ] {
        let (old, new) = (number(before, field), number(after, field));
        let tighter = match (old, new) {
            _ if old == new => continue,
            (None, Some(_)) => true,
            (Some(old), Some(new)) => (new > old) == is_lower_bound,
            (_, None) => false,
        };
        if tighter {
            diff.breaking.push(format!(
                "{label}: option `{option}` accepts less: `{field}` changed"
            ));
        } else {
            diff.settings
                .push(format!("{label}: option `{option}`: `{field}` changed"));
        }
    }
    for field in ["channel_types", "file_types"] {
        let (old, new) = (list(before, field), list(after, field));
        // No list accepts every type.
        let within = |some: &[Value], all: &[Value]| {
            all.is_empty() || (!some.is_empty() && some.iter().all(|kind| all.contains(kind)))
        };
        if !within(old, new) {
            diff.breaking.push(format!(
                "{label}: option `{option}` accepts less: `{field}` changed"
            ));
        } else if !within(new, old) {
            diff.settings
                .push(format!("{label}: option `{option}`: `{field}` changed"));
        }
    }
    let completes =
        |value: &Value| value.get("autocomplete").and_then(Value::as_bool) == Some(true);
    if completes(before) != completes(after) {
        diff.settings.push(format!(
            "{label}: option `{option}`: `autocomplete` changed"
        ));
    }
}

fn compare_choices<'a>(
    label: &str,
    option: &str,
    before: &'a Value,
    after: &'a Value,
    diff: &mut LockDiff,
) {
    let values = |value: &'a Value| -> Vec<&'a Value> {
        list(value, "choices")
            .iter()
            .filter_map(|choice| choice.get("value"))
            .collect()
    };
    let (old, new) = (values(before), values(after));
    for value in old.iter().filter(|value| !new.contains(value)) {
        diff.breaking.push(format!(
            "{label}: option `{option}` lost the choice value {value}"
        ));
    }
    if old.is_empty() && !new.is_empty() {
        diff.breaking.push(format!(
            "{label}: option `{option}` accepts only its choices now"
        ));
        return;
    }
    let renamed = list(before, "choices").iter().any(|choice| {
        list(after, "choices").iter().any(|current| {
            choice.get("value") == current.get("value") && choice.get("name") != current.get("name")
        })
    });
    if renamed {
        diff.cosmetic.push(format!(
            "{label}: option `{option}`: the names of its choices changed"
        ));
    }
    let kept = |all: &[&'a Value], other: &[&'a Value]| -> Vec<&'a Value> {
        all.iter()
            .filter(|value| other.contains(value))
            .copied()
            .collect()
    };
    if kept(&old, &new) != kept(&new, &old) {
        diff.cosmetic.push(format!(
            "{label}: option `{option}`: the order of its choices changed"
        ));
    }
    for value in new.iter().filter(|value| !old.contains(value)) {
        diff.additions.push(format!(
            "{label}: option `{option}` has a new choice value {value}"
        ));
    }
}

/// The `options` of a command or option; none when it has no list.
fn options(value: &Value) -> &[Value] {
    list(value, "options")
}

/// The list in `field` of `value`; empty when it has none.
fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Whether `before` and `after` are equal once the user-facing text
/// ([`COSMETIC_KEYS`]) is left out, recursively. Compares in place,
/// without building copies of either side.
fn equal_without_cosmetic(before: &Value, after: &Value) -> bool {
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => {
            // By key, so the result does not depend on the map's order.
            let significant = |key: &String| !COSMETIC_KEYS.contains(&key.as_str());
            before.keys().filter(|key| significant(key)).count()
                == after.keys().filter(|key| significant(key)).count()
                && before
                    .iter()
                    .filter(|(key, _)| significant(key))
                    .all(|(key, old)| {
                        after
                            .get(key)
                            .is_some_and(|new| equal_without_cosmetic(old, new))
                    })
        }
        (Value::Array(before), Value::Array(after)) => {
            before.len() == after.len()
                && before
                    .iter()
                    .zip(after)
                    .all(|(old, new)| equal_without_cosmetic(old, new))
        }
        (before, after) => before == after,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channel::ChannelType;
    use crate::command::{ChoiceValue, CommandOption, OptionKind};
    use crate::permissions::Permissions;
    use crate::user::Locale;

    fn ban() -> CommandSpec {
        CommandSpec::slash("ban", "Ban a member")
            .option(CommandOption::new(OptionKind::User, "member", "Who").required())
            .option(
                CommandOption::new(OptionKind::String, "reason", "Why")
                    .choice("Spam", ChoiceValue::String("spam".into()))
                    .choice("Abuse", ChoiceValue::String("abuse".into())),
            )
    }

    #[test]
    fn normalized_commands_render_and_compare_the_same() {
        let specs = [ban(), CommandSpec::user("Report user")];
        let normalized: Vec<NormalizedCommand> =
            specs.iter().map(CommandSpec::normalized).collect();
        let lock = render(&specs);
        assert_eq!(render_normalized(&normalized), lock);
        assert!(compare_normalized(&lock, &normalized).unwrap().is_empty());
        let fewer = &normalized[..1];
        assert_eq!(
            compare_normalized(&lock, fewer).unwrap(),
            compare(&lock, &specs[..1]).unwrap()
        );
    }

    #[test]
    fn rendering_is_stable_and_compares_clean() {
        let a = render(&[ban(), CommandSpec::user("Report user")]);
        let b = render(&[CommandSpec::user("Report user"), ban()]);
        assert_eq!(a, b, "registration order does not matter");
        assert!(a.ends_with('\n'));
        assert!(
            compare(&a, &[ban(), CommandSpec::user("Report user")])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn changes_are_classified() {
        let lock = render(&[ban(), CommandSpec::slash("info", "Show info")]);
        let changed = CommandSpec::slash("ban", "Ban someone from the server")
            .option(CommandOption::new(OptionKind::User, "member", "Who").required())
            .option(
                CommandOption::new(OptionKind::String, "reason", "Why")
                    .required()
                    .choice("Spam", ChoiceValue::String("spam".into()))
                    .choice("Raid", ChoiceValue::String("raid".into())),
            )
            .option(CommandOption::new(
                OptionKind::Integer,
                "days",
                "Delete messages",
            ))
            .default_member_permissions(Permissions::BAN_MEMBERS);
        let diff = compare(&lock, &[changed, CommandSpec::slash("help", "Get help")]).unwrap();
        assert_eq!(
            diff.breaking,
            [
                "/ban: option `reason` became required",
                "/ban: option `reason` lost the choice value \"abuse\"",
                "/info: command removed or renamed",
            ]
        );
        assert_eq!(
            diff.additions,
            [
                "/ban: option `reason` has a new choice value \"raid\"",
                "/ban: new option `days`",
                "/help: new command",
            ]
        );
        assert_eq!(
            diff.settings,
            ["/ban: `default_member_permissions` changed"]
        );
        assert!(
            diff.cosmetic.is_empty(),
            "structural changes are not cosmetic"
        );
        assert!(
            diff.to_string()
                .starts_with("Breaking for users:\n  - /ban")
        );
    }

    #[test]
    fn description_only_changes_are_cosmetic() {
        let lock = render(&[ban()]);
        let reworded = CommandSpec::slash("ban", "Ban a member from the server")
            .option(CommandOption::new(OptionKind::User, "member", "The member").required())
            .option(
                CommandOption::new(OptionKind::String, "reason", "Why")
                    .choice("Spam", ChoiceValue::String("spam".into()))
                    .choice("Abuse", ChoiceValue::String("abuse".into())),
            );
        let diff = compare(&lock, &[reworded]).unwrap();
        assert_eq!(
            diff.cosmetic,
            ["/ban: descriptions or translations changed"]
        );
        assert!(diff.breaking.is_empty() && diff.additions.is_empty());
    }

    #[test]
    fn a_changed_option_type_and_a_broken_lock_are_reported() {
        let lock = render(&[ban()]);
        let retyped = CommandSpec::slash("ban", "Ban a member")
            .option(CommandOption::new(OptionKind::String, "member", "Who").required())
            .option(CommandOption::new(OptionKind::String, "reason", "Why"));
        let diff = compare(&lock, &[retyped]).unwrap();
        assert_eq!(diff.breaking[0], "/ban: option `member` changed its type");
        assert_eq!(compare("{}", &[ban()]), Err(LockError));
    }

    #[test]
    fn translations_are_cosmetic_and_compared_by_locale() {
        let translated = || {
            ban()
                .name_localization(Locale::De, "bannen")
                .name_localization(Locale::Fr, "bannir")
        };
        let lock = render(&[translated()]);
        // The lock's translation map in another key order is the same map.
        let reordered = lock.replace(
            "\"de\": \"bannen\",\n      \"fr\": \"bannir\"",
            "\"fr\": \"bannir\",\n      \"de\": \"bannen\"",
        );
        assert_ne!(reordered, lock);
        assert!(compare(&reordered, &[translated()]).unwrap().is_empty());

        let changed = ban()
            .name_localization(Locale::De, "sperren")
            .name_localization(Locale::Fr, "bannir");
        let diff = compare(&lock, &[changed]).unwrap();
        assert_eq!(
            diff.cosmetic,
            ["/ban: descriptions or translations changed"]
        );
        assert!(diff.breaking.is_empty() && diff.additions.is_empty() && diff.settings.is_empty());

        // discord: developers/interactions/application-commands.mdx,
        // "Localization": "Any localized values that are identical to the
        // default will be ignored."
        let with_default = translated().name_localization(Locale::EnUs, "ban");
        assert!(compare(&lock, &[with_default]).unwrap().is_empty());
        let removed = compare(&lock, &[ban()]).unwrap();
        assert_eq!(
            removed.cosmetic,
            ["/ban: descriptions or translations changed"]
        );
    }

    #[test]
    fn nested_description_changes_are_cosmetic_and_nested_options_are_matched() {
        let group = |description: &str, extra: bool| {
            let mut sub = CommandSpec::slash("ban", "Ban a member")
                .option(CommandOption::new(OptionKind::User, "member", description).required());
            if extra {
                sub = sub.option(CommandOption::boolean("silent", "Quietly"));
            }
            CommandSpec::slash("mod", "Moderation").option(sub.into_option())
        };
        let lock = render(&[group("Who", false)]);
        assert!(compare(&lock, &[group("Who", false)]).unwrap().is_empty());
        let reworded = compare(&lock, &[group("The member", false)]).unwrap();
        assert_eq!(
            reworded.cosmetic,
            ["/mod: descriptions or translations changed"]
        );
        let extended = compare(&lock, &[group("Who", true)]).unwrap();
        assert_eq!(extended.additions, ["/mod ban: new option `silent`"]);
        assert!(extended.cosmetic.is_empty());
    }

    #[test]
    fn reordering_breaks_nothing_and_sets_compare_in_any_order() {
        use crate::interaction::InteractionContextType;

        let lock = render(&[ban().contexts([
            InteractionContextType::Guild,
            InteractionContextType::PrivateChannel,
        ])]);
        let contexts = ban().contexts([
            InteractionContextType::PrivateChannel,
            InteractionContextType::Guild,
        ]);
        // discord: developers/interactions/application-commands.mdx:
        // `contexts` restricts where a command is shown; its order means
        // nothing.
        assert!(compare(&lock, &[contexts]).unwrap().is_empty());

        // discord: developers/interactions/application-commands.mdx,
        // "Application Command Object": "Required `options` must be listed
        // before optional options". Order is shown to users, but moving
        // options or choices breaks and adds nothing.
        let lock = render(&[ban()]);
        let reordered = CommandSpec::slash("ban", "Ban a member")
            .option(
                CommandOption::new(OptionKind::String, "reason", "Why")
                    .choice("Abuse", ChoiceValue::String("abuse".into()))
                    .choice("Spam", ChoiceValue::String("spam".into())),
            )
            .option(CommandOption::new(OptionKind::User, "member", "Who").required());
        assert_ne!(reordered.normalized(), ban().normalized());
        let diff = compare(&lock, &[reordered]).unwrap();
        assert!(diff.breaking.is_empty() && diff.additions.is_empty() && diff.settings.is_empty());
        assert_eq!(
            diff.cosmetic,
            [
                "/ban: option `reason`: the order of its choices changed",
                "/ban: the order of the options changed",
            ]
        );
    }

    #[test]
    fn what_an_option_accepts_is_compared() {
        let with = |option: CommandOption| [CommandSpec::slash("set", "Set").option(option)];
        let check = |before: CommandOption, after: CommandOption| {
            compare(&render(&with(before)), &with(after)).unwrap()
        };
        let number = || CommandOption::new(OptionKind::Integer, "size", "How big");
        let text = || CommandOption::new(OptionKind::String, "name", "Which");

        for (before, after, field, option) in [
            (number(), number().min_value(1.0), "min_value", "size"),
            (
                number().min_value(1.0),
                number().min_value(2.0),
                "min_value",
                "size",
            ),
            (
                number().max_value(9.0),
                number().max_value(8.0),
                "max_value",
                "size",
            ),
            (text(), text().min_length(2), "min_length", "name"),
            (
                text().max_length(20),
                text().max_length(10),
                "max_length",
                "name",
            ),
        ] {
            let tighter = check(before.clone(), after.clone());
            assert_eq!(
                tighter.breaking,
                [format!(
                    "/set: option `{option}` accepts less: `{field}` changed"
                )]
            );
            assert_eq!(tighter.len(), 1);
            let looser = check(after, before);
            assert_eq!(
                looser.settings,
                [format!("/set: option `{option}`: `{field}` changed")]
            );
            assert_eq!(looser.len(), 1);
        }

        let channel = |types: &[i64]| {
            CommandOption::new(OptionKind::Channel, "in", "Where")
                .channel_types(types.iter().copied().map(ChannelType::from_value))
        };
        for (before, after) in [
            (channel(&[]), channel(&[0])),
            (channel(&[0, 5]), channel(&[0])),
            (channel(&[0]), channel(&[5])),
        ] {
            assert_eq!(
                check(before, after).breaking,
                ["/set: option `in` accepts less: `channel_types` changed"]
            );
        }
        let wider = check(channel(&[0]), channel(&[0, 5]));
        assert_eq!(
            wider.settings,
            ["/set: option `in`: `channel_types` changed"]
        );
        assert_eq!(wider.len(), 1);

        let completed = check(text(), text().autocomplete());
        assert_eq!(
            completed.settings,
            ["/set: option `name`: `autocomplete` changed"]
        );
        assert_eq!(
            check(text().required(), text()).settings,
            ["/set: option `name` became optional"]
        );
    }

    #[test]
    fn choices_that_limit_an_option_and_their_names_are_compared() {
        let with = |option: CommandOption| [CommandSpec::slash("set", "Set").option(option)];
        let text = || CommandOption::new(OptionKind::String, "name", "Which");
        let red = |name: &str| text().choice(name, ChoiceValue::String("red".into()));

        let limited = compare(&render(&with(text())), &with(red("Red"))).unwrap();
        assert_eq!(
            limited.breaking,
            ["/set: option `name` accepts only its choices now"]
        );
        assert_eq!(limited.len(), 1);

        let renamed = compare(&render(&with(red("Red"))), &with(red("Dark red"))).unwrap();
        assert_eq!(
            renamed.cosmetic,
            ["/set: option `name`: the names of its choices changed"]
        );
        assert_eq!(renamed.len(), 1);
    }

    #[test]
    fn a_difference_no_class_knows_is_still_a_difference() {
        let lock = render(&[ban()]).replace("\"name\": \"ban\"", "\"name\": \"ban\", \"new\": 1");
        let diff = compare(&lock, &[ban()]).unwrap();
        assert_eq!(diff.settings, ["/ban: changed"]);
    }

    /// `count` commands; with `variant`, some of them changed, removed,
    /// added or duplicated.
    fn commands(count: usize, variant: usize) -> Vec<CommandSpec> {
        let mut specs: Vec<CommandSpec> = (0..count)
            .filter(|index| !(variant == 3 && index % 7 == 3))
            .map(|index| {
                let description = if variant == 1 && index % 5 == 0 {
                    format!("Runs task {index} in the background")
                } else {
                    format!("Runs task {index}")
                };
                let mut spec = CommandSpec::slash(format!("task-{index:03}"), description)
                    .name_localization(Locale::De, format!("aufgabe-{index:03}"))
                    .option(CommandOption::string("target", "What to run it on").required())
                    .option(
                        CommandOption::new(OptionKind::Number, "ratio", "How much")
                            .value_range(Some(0.25), Some(10.0)),
                    );
                if variant == 2 && index % 4 == 1 {
                    spec = spec.option(CommandOption::boolean("verbose", "Log every step"));
                }
                spec
            })
            .collect();
        if variant == 4 {
            specs.push(CommandSpec::slash("task-002", "A second definition"));
            specs.push(CommandSpec::user("Report user"));
        }
        specs
    }

    #[test]
    fn rendered_locks_compare_like_parsed_ones() {
        // The same lock without render's layout is parsed as a whole;
        // reading a rendered lock command by command must agree with it.
        for saved in 0..5 {
            let lock = render(&commands(12, saved));
            let value: Value = serde_json::from_str(&lock).unwrap();
            let compact = value.to_string();
            let spaced = lock.replace(": ", " : ");
            for current in 0..5 {
                let specs = commands(12, current);
                let diff = compare(&lock, &specs).unwrap();
                assert_eq!(
                    diff,
                    compare(&compact, &specs).unwrap(),
                    "{saved} {current}"
                );
                assert_eq!(diff, compare(&spaced, &specs).unwrap(), "{saved} {current}");
                assert_eq!(diff.is_empty(), saved == current, "{saved} {current}");
            }
        }
        // A hand-edited block that no longer parses on its own falls back
        // to the whole lock, which is still valid JSON.
        let lock = render(&commands(3, 0));
        let edited = lock.replacen("\n  },\n  {", "\n  }\n  ,\n  {", 1);
        assert_eq!(
            compare(&edited, &commands(3, 1)).unwrap(),
            compare(&lock, &commands(3, 1)).unwrap()
        );
        assert_eq!(compare("[]\n", &[]), Ok(LockDiff::default()));
        assert_eq!(
            compare("[]", &commands(1, 0)).unwrap().additions,
            ["/task-000: new command"]
        );
        for broken in ["[\n  {\n  }", "[\n  {\"a\": 1\n  },\n  x\n]", "[\n\n]x"] {
            assert_eq!(compare(broken, &[]), Err(LockError), "{broken}");
        }
    }

    /// [`compare_normalized`] with the lock parsed as a whole.
    fn compare_parsed(lock: &str, commands: &[NormalizedCommand]) -> Result<LockDiff, LockError> {
        match serde_json::from_str::<Value>(lock) {
            Ok(Value::Array(saved)) => Ok(diff(saved.iter(), commands)),
            _ => Err(LockError),
        }
    }

    #[test]
    fn locks_read_element_by_element_compare_like_parsed_ones() {
        let normalized = |value: Value| NormalizedCommand::from_value(value);
        let commands = [
            normalized(serde_json::json!({
                "type": 1, "name": "say", "description": "Say \"hi\"\n",
                "name_localizations": {"de": "sagen", "fr": "dire"},
                "options": [{"type": 4, "name": "n", "description": "N",
                    "min_value": -5, "max_value": 18_446_744_073_709_551_615_u64,
                    "choices": [{"name": "Viertel", "value": 0.25}, {"name": "Über", "value": -1}]}]
            })),
            normalized(serde_json::json!({"type": 2, "name": "Report user"})),
            normalized(serde_json::json!({"type": 1, "name": "\u{fc}ber", "description": "x"})),
        ];
        let rendered = render_normalized(&commands);
        let locks = [
            rendered.clone(),
            serde_json::from_str::<Value>(&rendered)
                .unwrap()
                .to_string(),
            rendered.replace("sagen", "sag"),
            rendered.replace("\"de\"", "\"d\\u0065\""),
            rendered.replace("-5", "-05"),
            rendered.replace("-5", "-5.0"),
            rendered.replace("-5", "-5e0"),
            rendered.replace("-5", "-0"),
            rendered.replace("18446744073709551615", "18446744073709551616"),
            rendered.replace("0.25", "0.250"),
            rendered.replace(
                "\"de\": \"sagen\",",
                "\"de\": \"sagen\", \"de\": \"sagen\",",
            ),
            rendered.replacen("\"type\": 2", "\"type\": 2, \"name\": \"Report\"", 1),
            rendered.replace('[', "[ \t\r\n"),
            rendered.replace(']', "]x"),
            rendered.replace("\"Report user\"", "\"Report\u{1}user\""),
            rendered.replacen('{', "1, null, true, \"text\", [], {", 1),
            "[]".to_owned(),
            " [ ] ".to_owned(),
            "[1 2]".to_owned(),
            "{}".to_owned(),
            String::new(),
        ];
        for lock in &locks {
            assert_eq!(
                compare_normalized(lock, &commands),
                compare_parsed(lock, &commands),
                "{lock}"
            );
            for count in 0..commands.len() {
                assert_eq!(
                    compare_normalized(lock, &commands[count..]),
                    compare_parsed(lock, &commands[count..]),
                    "{lock}"
                );
            }
        }
        assert!(compare_normalized(&rendered, &commands).unwrap().is_empty());
    }

    #[test]
    fn duplicate_and_non_object_entries_keep_their_meaning() {
        let lock = render(&[ban()]);
        // The last of two commands with the same type and name counts.
        let renamed_first = CommandSpec::slash("ban", "Ban someone");
        assert!(compare(&lock, &[renamed_first, ban()]).unwrap().is_empty());
        // Entries of the lock that are not objects are ignored.
        let padded = lock.replacen('[', "[1, \"x\", ", 1);
        assert!(compare(&padded, &[ban()]).unwrap().is_empty());
        let menu = render(&[CommandSpec::user("Report user")]);
        let diff = compare(&menu, &[CommandSpec::message("Report user")]).unwrap();
        assert_eq!(diff.breaking, ["`Report user`: command removed or renamed"]);
        assert_eq!(diff.additions, ["`Report user`: new command"]);
    }
}
