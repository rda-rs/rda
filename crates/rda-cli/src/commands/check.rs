//! `rda commands check` (also `rda lock check`): fails while the bot's
//! commands differ from the committed `commands.lock`, so command changes
//! cannot reach a release without showing up in review.
//!
//! It needs no token and sends no request: the commands come from the bot
//! (or `--from`), the lock from the repository. The differences are
//! classified like the `rda-test` lock test does (breaking for users,
//! additions, settings, cosmetic). `--update` rewrites the lock instead.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rda_model::command_lock;

use crate::args::Args;
use crate::config::Settings;
use crate::dev::build::Target;
use crate::{EXIT_DRIFT, EXIT_FAILED, EXIT_OK, Streams, usage_error};

use super::manifest;

/// The help text of `rda commands check`.
pub(crate) const USAGE: &str = "\
Usage: rda commands check [OPTIONS]
       rda lock check [OPTIONS]

Compare the bot's commands with the lock file and fail when they differ,
for CI. The differences are grouped: breaking for users, additions,
settings, cosmetic. No token is needed and nothing is sent to Discord.

The commands are read from the bot: it is built and run with
RDA_EXPORT_COMMANDS set. --from reads a saved manifest instead.

Options:
  --lock <FILE>       The lock file (default: commands.lock)
  --update            Write the bot's commands to the lock file instead
  --from <FILE>       Read the commands from a saved manifest
  --bin <NAME>        The bot's binary, if the package has several
  --package <NAME>    The bot's package, in a workspace
  -h, --help          Show this help

Exit codes: 0 when the lock matches (or was written), 1 when that failed or
there is no lock, 2 for a wrong command line, 3 when the commands changed
but the lock did not.";

/// The default lock file name.
const LOCK: &str = "commands.lock";

/// The parsed options.
struct Options {
    lock: PathBuf,
    update: bool,
    from: Option<OsString>,
    target: Target,
}

/// Runs `rda commands check <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    let vars = match Settings::load(Path::new(".")) {
        Ok(settings) => settings.file_vars().to_vec(),
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    match manifest::load(options.from.as_ref(), &options.target, &vars) {
        Ok(manifest) => check(&options, &manifest.commands, streams),
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            EXIT_FAILED
        }
    }
}

/// Parses the options; `None` for `--help`.
fn parse(args: &[OsString]) -> Result<Option<Options>, String> {
    let args = Args::parse(
        args,
        &["--update"],
        &["--lock", "--from", "--bin", "--package"],
    )?;
    if args.help {
        return Ok(None);
    }
    args.at_most(0)?;
    Ok(Some(Options {
        lock: PathBuf::from(args.value("--lock").unwrap_or(LOCK)),
        update: args.flag("--update"),
        from: args.value("--from").map(OsString::from),
        target: Target {
            package: args.value("--package").map(str::to_owned),
            bin: args.value("--bin").map(str::to_owned),
            release: false,
        },
    }))
}

/// Compares `commands` with the lock file, or rewrites it.
fn check(
    options: &Options,
    commands: &[rda_model::command::NormalizedCommand],
    streams: &mut Streams<'_>,
) -> u8 {
    let path = options.lock.display();
    if options.update {
        return match std::fs::write(&options.lock, command_lock::render_normalized(commands)) {
            Ok(()) => {
                let _ = writeln!(
                    streams.out,
                    "Wrote {} command(s) to {path}.",
                    commands.len()
                );
                EXIT_OK
            }
            Err(error) => {
                let _ = writeln!(streams.err, "error: cannot write {path}: {error}");
                EXIT_FAILED
            }
        };
    }
    let lock = match std::fs::read_to_string(&options.lock) {
        Ok(lock) => lock,
        Err(error) => {
            let _ = writeln!(
                streams.err,
                "error: cannot read {path}: {error}; create it with `rda commands check \
                 --update` and commit it"
            );
            return EXIT_FAILED;
        }
    };
    match command_lock::compare_normalized(&lock, commands) {
        Ok(diff) if diff.is_empty() => {
            let _ = writeln!(streams.out, "{path} is up to date.");
            EXIT_OK
        }
        Ok(diff) => {
            let _ = write!(
                streams.out,
                "The commands differ from {path}:\n{diff}\nReview the changes, then run \
                 `rda commands check --update` and commit {path}.\n"
            );
            EXIT_DRIFT
        }
        Err(error) => {
            let _ = writeln!(streams.err, "error: {path}: {error}");
            EXIT_FAILED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"{"format": 1, "bot_permissions": "0", "commands": [
        {"type": 1, "name": "ping", "description": "Checks that the bot is online"}
    ]}"#;

    fn run_in(dir: &Path, args: &[&str]) -> (u8, String, String) {
        let mut args: Vec<OsString> = args.iter().map(OsString::from).collect();
        args.extend([OsString::from("--lock"), dir.join("commands.lock").into()]);
        let options = parse(&args).unwrap().unwrap();
        let manifest = manifest::parse(MANIFEST).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = check(
            &options,
            &manifest.commands,
            &mut Streams {
                out: &mut out,
                err: &mut err,
            },
        );
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rda-cli-check-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_lock_is_an_error_until_written() {
        let dir = dir("missing");
        let (code, _, err) = run_in(&dir, &[]);
        assert_eq!(code, EXIT_FAILED);
        assert!(err.contains("--update"), "{err}");
        let (code, out, _) = run_in(&dir, &["--update"]);
        assert_eq!(code, EXIT_OK, "{out}");
        let (code, out, _) = run_in(&dir, &[]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("up to date"), "{out}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_stale_lock_fails_with_the_classified_changes() {
        let dir = dir("stale");
        std::fs::write(
            dir.join("commands.lock"),
            r#"[{"type": 1, "name": "ping", "description": "Checks the bot"},
                {"type": 1, "name": "ban-member", "description": "Bans a member"}]"#,
        )
        .unwrap();
        let (code, out, _) = run_in(&dir, &[]);
        assert_eq!(code, EXIT_DRIFT);
        assert!(out.contains("Breaking for users"), "{out}");
        assert!(
            out.contains("/ban-member: command removed or renamed"),
            "{out}"
        );
        assert!(out.contains("Cosmetic"), "{out}");
        std::fs::write(dir.join("commands.lock"), "{}").unwrap();
        assert_eq!(run_in(&dir, &[]).0, EXIT_FAILED, "not a lock");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn options_are_checked() {
        let args: Vec<OsString> = ["extra"].iter().map(OsString::from).collect();
        assert!(parse(&args).is_err());
        let args: Vec<OsString> = ["--apply"].iter().map(OsString::from).collect();
        assert!(parse(&args).is_err());
    }
}
