//! A test that keeps the command lock file up to date.
//!
//! Call [`assert_commands_lock`] from a test with the bot's commands. It
//! passes while the lock file matches, and fails with a classified list of
//! changes (breaking for users, additions, settings, cosmetic) when the
//! commands changed but the lock did not, so command changes show up in
//! review. Run the tests once with the environment variable
//! [`UPDATE_ENV`] set to rewrite the lock, then commit it.
//!
//! # Examples
//!
//! ```no_run
//! # fn commands() -> Vec<rda_model::command::CommandSpec> { Vec::new() }
//! #[test]
//! fn commands_lock_is_up_to_date() {
//!     rda_test::commands::assert_commands_lock(
//!         concat!(env!("CARGO_MANIFEST_DIR"), "/commands.lock"),
//!         &commands(),
//!     );
//! }
//! ```
//!
//! With a built client, pass `client.commands()`.

use std::path::Path;

use rda_model::command::CommandSpec;
use rda_model::command_lock::{compare, render};

/// The environment variable that makes [`assert_commands_lock`] rewrite
/// the lock file instead of failing.
pub const UPDATE_ENV: &str = "RDA_UPDATE_COMMANDS_LOCK";

/// Checks that the lock file at `path` matches `commands`.
///
/// - The file matches: the test passes.
/// - [`UPDATE_ENV`] is set: the file is rewritten and the test passes.
/// - The file does not exist: it is written, and the test fails once
///   asking you to commit it, so that a missing lock never passes in CI.
/// - The file differs: the test fails with the changes, classified.
///
/// Line endings are compared without regard to `\r\n` versus `\n`.
///
/// # Panics
///
/// When the lock is missing or out of date, or cannot be read or written.
#[track_caller]
pub fn assert_commands_lock(path: impl AsRef<Path>, commands: &[CommandSpec]) {
    let path = path.as_ref();
    let rendered = render(commands);
    let write = || {
        std::fs::write(path, &rendered).unwrap_or_else(|error| {
            panic!(
                "cannot write the command lock `{}`: {error}",
                path.display()
            )
        });
    };
    let saved = match std::fs::read_to_string(path) {
        Ok(saved) => saved.replace("\r\n", "\n"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            write();
            panic!(
                "the command lock `{}` did not exist and was created; commit it",
                path.display()
            );
        }
        Err(error) => panic!("cannot read the command lock `{}`: {error}", path.display()),
    };
    if saved == rendered {
        return;
    }
    if std::env::var_os(UPDATE_ENV).is_some() {
        write();
        return;
    }
    let changes = match compare(&saved, commands) {
        Ok(diff) if diff.is_empty() => "only the formatting differs\n".to_owned(),
        Ok(diff) => diff.to_string(),
        Err(error) => format!("{error}\n"),
    };
    panic!(
        "the commands changed but the command lock `{}` did not:\n{changes}\
         Review the changes, then run the tests with {UPDATE_ENV}=1 to update the lock and \
         commit it.",
        path.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use rda_model::command::{CommandOption, OptionKind};

    fn lock_path(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join("rda-test-commands-lock");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.lock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn a_missing_lock_is_created_and_then_passes() {
        let path = lock_path("missing");
        let commands = [CommandSpec::slash("roll", "Roll a die")];
        let first = std::panic::catch_unwind(|| assert_commands_lock(&path, &commands));
        let message = *first.unwrap_err().downcast::<String>().unwrap();
        assert!(
            message.contains("did not exist and was created"),
            "{message}"
        );
        assert_commands_lock(&path, &commands);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_stale_lock_fails_with_the_classified_changes() {
        let path = lock_path("stale");
        std::fs::write(&path, render(&[CommandSpec::slash("roll", "Roll a die")])).unwrap();
        let changed = [CommandSpec::slash("roll", "Roll a die").option(
            CommandOption::new(OptionKind::Integer, "sides", "Number of sides").required(),
        )];
        let failure = std::panic::catch_unwind(|| assert_commands_lock(&path, &changed));
        let message = *failure.unwrap_err().downcast::<String>().unwrap();
        assert!(message.contains("Breaking for users:"), "{message}");
        assert!(
            message.contains("/roll: new required option `sides`"),
            "{message}"
        );
        assert!(message.contains(UPDATE_ENV), "{message}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn windows_line_endings_still_match() {
        let path = lock_path("crlf");
        let commands = [CommandSpec::slash("roll", "Roll a die")];
        std::fs::write(&path, render(&commands).replace('\n', "\r\n")).unwrap();
        assert_commands_lock(&path, &commands);
        let _ = std::fs::remove_file(&path);
    }
}
