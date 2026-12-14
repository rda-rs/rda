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
//!   new required option, a removed choice value;
//! - **additions**: a new command, a new optional option, a new choice;
//! - **settings**: default permissions, contexts, installation types,
//!   `nsfw` or the entry point handler changed;
//! - **cosmetic**: only descriptions or translations changed.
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
    let mut commands: Vec<Value> = commands
        .iter()
        .map(|command| command.as_value().clone())
        .collect();
    commands.sort_by_key(key);
    let mut text = serde_json::to_string_pretty(&Value::Array(commands))
        .unwrap_or_else(|_| String::from("[]"));
    text.push('\n');
    text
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
    /// entry point handler.
    pub settings: Vec<String>,
    /// Commands whose descriptions or translations changed.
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
    let Ok(Value::Array(saved)) = serde_json::from_str::<Value>(lock) else {
        return Err(LockError);
    };
    let old: BTreeMap<(u64, String), Value> = saved
        .into_iter()
        .filter(Value::is_object)
        .map(|value| (key(&value), value))
        .collect();
    let new: BTreeMap<(u64, String), Value> = commands
        .iter()
        .map(|command| {
            let value = command.as_value().clone();
            (key(&value), value)
        })
        .collect();

    let mut diff = LockDiff::default();
    for (key, before) in &old {
        let label = label(key);
        match new.get(key) {
            None => diff
                .breaking
                .push(format!("{label}: command removed or renamed")),
            Some(after) => compare_command(&label, before, after, &mut diff),
        }
    }
    for key in new.keys().filter(|key| !old.contains_key(key)) {
        diff.additions.push(format!("{}: new command", label(key)));
    }
    Ok(diff)
}

/// A command's identity: its type and name.
fn key(command: &Value) -> (u64, String) {
    let kind = command.get("type").and_then(Value::as_u64).unwrap_or(1);
    let name = command
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    (kind, name.to_owned())
}

/// How a command is named in messages: `/name` for slash commands.
fn label((kind, name): &(u64, String)) -> String {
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
    let empty = Vec::new();
    let options = |value: &Value| value.get("options").and_then(Value::as_array).cloned();
    compare_options(
        label,
        options(before).as_ref().unwrap_or(&empty),
        options(after).as_ref().unwrap_or(&empty),
        diff,
    );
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
    if without_cosmetic(before) == without_cosmetic(after) {
        diff.cosmetic
            .push(format!("{label}: descriptions or translations changed"));
    }
}

fn compare_options(label: &str, before: &[Value], after: &[Value], diff: &mut LockDiff) {
    let name = |option: &Value| {
        option
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let required = |option: &Value| option.get("required").and_then(Value::as_bool) == Some(true);
    let new: BTreeMap<String, &Value> = after.iter().map(|option| (name(option), option)).collect();
    for old in before {
        let option = name(old);
        let Some(current) = new.get(&option) else {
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
        }
        compare_choices(label, &option, old, current, diff);
        let nested = |value: &Value| value.get("options").and_then(Value::as_array).cloned();
        if let (Some(old_nested), Some(new_nested)) = (nested(old), nested(current)) {
            compare_options(&format!("{label} {option}"), &old_nested, &new_nested, diff);
        } else if nested(old).is_some() || nested(current).is_some() {
            let empty = Vec::new();
            compare_options(
                &format!("{label} {option}"),
                nested(old).as_ref().unwrap_or(&empty),
                nested(current).as_ref().unwrap_or(&empty),
                diff,
            );
        }
    }
    let old_names: Vec<String> = before.iter().map(name).collect();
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
}

fn compare_choices(label: &str, option: &str, before: &Value, after: &Value, diff: &mut LockDiff) {
    let values = |value: &Value| -> Vec<Value> {
        value
            .get("choices")
            .and_then(Value::as_array)
            .map(|choices| {
                choices
                    .iter()
                    .filter_map(|choice| choice.get("value").cloned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (old, new) = (values(before), values(after));
    for value in old.iter().filter(|value| !new.contains(value)) {
        diff.breaking.push(format!(
            "{label}: option `{option}` lost the choice value {value}"
        ));
    }
    for value in new.iter().filter(|value| !old.contains(value)) {
        diff.additions.push(format!(
            "{label}: option `{option}` has a new choice value {value}"
        ));
    }
}

/// `value` without the user-facing text, recursively.
fn without_cosmetic(value: &Value) -> Value {
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, _)| !COSMETIC_KEYS.contains(&key.as_str()))
                .map(|(key, child)| (key.clone(), without_cosmetic(child)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(without_cosmetic).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{ChoiceValue, CommandOption, OptionKind};
    use crate::permissions::Permissions;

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
}
