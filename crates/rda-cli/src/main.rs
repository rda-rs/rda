//! The `rda` command-line tool for RDA bots.
//!
//! `main` only dispatches: each command lives in its own module and
//! returns its exit code, so the commands stay testable without a
//! process. Exit codes: 0 for success, 1 when the command failed (a file, the
//! build, a request, or the bot or Discord refused it), 2 for a wrong command
//! line, and 3 when a comparison ran and found a difference, so that a CI job
//! can tell a stale lock file from a failure. The help of each command lists
//! its codes.
//!
//! Commands:
//!
//! - `rda new <NAME>`: creates a bot project from a template (see
//!   [`new`]).
//! - `rda dev`: rebuilds and restarts the bot on every change (see
//!   [`dev`]).
//! - `rda commands diff|sync`: compares the bot's commands with the
//!   registered ones and syncs them (see [`commands`]).
//! - `rda commands check` (or `rda lock check`): fails while the bot's
//!   commands differ from `commands.lock`, for CI (see
//!   [`commands::check`]).
//! - `rda perms calc|explain`: converts between permission names and
//!   values (see [`perms`]).
//! - `rda invite`: prints the bot's invite link, optionally with the
//!   permissions its commands declare (see [`invite`]).
//! - `rda i18n check [DIR]`: checks Fluent translation files (see
//!   [`i18n`]).
//! - `rda linked-roles sync`: registers the application's role
//!   connection metadata records from a file (see [`linked_roles`]).
//! - `rda entitlements test`: creates and deletes test entitlements (see
//!   [`entitlements`]).
//! - `rda skus pull`: writes the application's SKUs into `skus.lock`,
//!   or checks the file with `--check` (see [`skus`]).
//! - `rda webhooks enable|disable|status`: the application's webhook
//!   events (see [`webhooks`]).
//! - `rda jobs`: lists, inspects, retries, cancels and purges the bot's
//!   durable jobs through the bot's own binary (see [`jobs`]).
//! - `rda reshard status|request`: shows or changes the shard count of
//!   processes that reshard together (see [`reshard`]).
//! - `rda fatal status|clear`: shows or removes the marker a bot leaves
//!   when it stopped for good (see [`fatal`]).
//! - `rda replay summary|dump`: inspects a recording of a bot's traffic
//!   (see [`replay`]).

mod args;
mod commands;
mod config;
mod dev;
mod entitlements;
mod fatal;
mod i18n;
mod invite;
mod jobs;
mod linked_roles;
mod new;
mod perms;
mod replay;
mod reshard;
mod rest;
mod skus;
mod webhooks;

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

// Not named by the code: `rda jobs` reaches the store through the bot's
// own binary.
use rda_store as _;

/// Success, or a check with warnings only.
pub(crate) const EXIT_OK: u8 = 0;
/// The command failed, or a check found errors.
pub(crate) const EXIT_FAILED: u8 = 1;
/// The command line was wrong.
pub(crate) const EXIT_USAGE: u8 = 2;
/// A comparison found a difference: the lock file, the registered commands or
/// the registered records are not what the bot has.
pub(crate) const EXIT_DRIFT: u8 = 3;

/// The help text of `rda`.
const USAGE: &str = "\
rda: command-line tool for RDA bots

Usage: rda <COMMAND> [ARGS]

Commands:
  new <NAME>         Create a bot project
  dev                Run the bot, rebuilding and restarting it on changes
  commands diff      Compare the bot's commands with the registered ones
  commands sync      Sync them (a dry run unless --apply)
  commands check     Compare them with commands.lock, for CI
  lock check         The same as commands check
  perms calc <NAME>  Add up permissions by name
  perms explain <N>  List the permissions in a value
  invite             Print the bot's invite link
  i18n check [DIR]   Check Fluent translation files (DIR defaults to locales)
  linked-roles sync  Register the linked role metadata records from a file
  entitlements test  Create or delete a test entitlement
  skus pull          Write the application's SKUs into skus.lock
  webhooks enable    Turn on webhook events (also disable, status)
  jobs <COMMAND>     List, inspect, retry, cancel and purge the bot's jobs
  reshard status     Show the shard generation of processes resharding together
  reshard request    Ask them to move to a new shard count
  fatal status       Show the bot's fatal error marker (also clear)
  replay summary     Summarize a recording of the bot's traffic (also dump)
  help               Show this help

Options:
  -h, --help         Show this help
  -V, --version      Show the version

Exit codes: 0 for success, 1 for a failure, 2 for a wrong command line, 3 when
a comparison (commands diff and check, skus pull --check, linked-roles sync)
found a difference.

Run `rda <COMMAND> --help` for the options of a command.";

/// Where a command writes: `out` for its results, `err` for errors and
/// usage hints.
pub(crate) struct Streams<'a> {
    /// The standard output, or a buffer in tests.
    pub(crate) out: &'a mut dyn Write,
    /// The standard error, or a buffer in tests.
    pub(crate) err: &'a mut dyn Write,
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr().lock();
    let code = run(
        &args,
        &mut Streams {
            out: &mut out,
            err: &mut err,
        },
    );
    let _ = out.flush();
    ExitCode::from(code)
}

/// Runs `rda <args>` and returns the exit code.
fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    match args.first().map(|arg| arg.to_string_lossy()).as_deref() {
        Some("new") => new::run(&args[1..], streams),
        Some("dev") => dev::run(&args[1..], streams),
        Some("commands") => commands::run(&args[1..], streams),
        Some("lock") => lock(&args[1..], streams),
        Some("perms") => perms::run(&args[1..], streams),
        Some("invite") => invite::run(&args[1..], streams),
        Some("i18n") => i18n::run(&args[1..], streams),
        Some("linked-roles") => linked_roles::run(&args[1..], streams),
        Some("entitlements") => entitlements::run(&args[1..], streams),
        Some("skus") => skus::run(&args[1..], streams),
        Some("webhooks") => webhooks::run(&args[1..], streams),
        Some("jobs") => jobs::run(&args[1..], streams),
        Some("reshard") => reshard::run(&args[1..], streams),
        Some("fatal") => fatal::run(&args[1..], streams),
        Some("replay") => replay::run(&args[1..], streams),
        Some("help" | "-h" | "--help") => {
            let _ = writeln!(streams.out, "{USAGE}");
            EXIT_OK
        }
        Some("-V" | "--version") => {
            let _ = writeln!(streams.out, "rda {}", env!("CARGO_PKG_VERSION"));
            EXIT_OK
        }
        Some(other) => {
            let _ = writeln!(streams.err, "error: unknown command `{other}`\n\n{USAGE}");
            EXIT_USAGE
        }
        None => {
            let _ = writeln!(streams.err, "error: missing command\n\n{USAGE}");
            EXIT_USAGE
        }
    }
}

/// Runs `rda lock <args>`: only `check`, the same as
/// `rda commands check`.
fn lock(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    match args.first().map(|arg| arg.to_string_lossy()).as_deref() {
        Some("check") => commands::check::run(&args[1..], streams),
        Some("-h" | "--help") => {
            let _ = writeln!(streams.out, "{}", commands::check::USAGE);
            EXIT_OK
        }
        Some(other) => usage_error(
            streams,
            commands::check::USAGE,
            &format!("unknown lock command `{other}`"),
        ),
        None => usage_error(
            streams,
            commands::check::USAGE,
            "missing the lock command: check",
        ),
    }
}

/// Prints `message` and the help text `usage` of a command to the error
/// stream; returns the usage exit code.
pub(crate) fn usage_error(streams: &mut Streams<'_>, usage: &str, message: &str) -> u8 {
    let _ = writeln!(streams.err, "error: {message}\n\n{usage}");
    EXIT_USAGE
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the tool with `args`; returns the exit code, stdout and stderr.
    fn run_with(args: &[&str]) -> (u8, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &args,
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

    #[test]
    fn help_and_version_succeed() {
        for args in [&["help"][..], &["--help"], &["-h"]] {
            let (code, out, _) = run_with(args);
            assert_eq!(code, EXIT_OK);
            assert!(out.contains("i18n check [DIR]"), "{out}");
            assert!(out.contains("new <NAME>"), "{out}");
        }
        let (code, out, _) = run_with(&["--version"]);
        assert_eq!(code, EXIT_OK);
        assert_eq!(out, format!("rda {}\n", env!("CARGO_PKG_VERSION")));
        let (code, out, _) = run_with(&["i18n", "check", "--help"]);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("--strict"), "{out}");
    }

    #[test]
    fn unknown_or_missing_commands_are_usage_errors() {
        for args in [
            &[][..],
            &["deploy"],
            &["i18n"],
            &["i18n", "fix"],
            &["i18n", "check", "--verbose"],
            &["i18n", "check", "--format", "yaml"],
            &["i18n", "check", "--default"],
            &["i18n", "check", "one", "two"],
            &["lock"],
            &["lock", "fix"],
            &["linked-roles"],
            &["linked-roles", "push"],
            &["entitlements", "test"],
            &["entitlements", "test", "--sku", "1"],
            &["skus"],
            &["skus", "push"],
            &["skus", "pull", "--apply"],
            &["webhooks"],
            &["webhooks", "enable"],
            &["webhooks", "enable", "--url", "http://bot.example.com"],
            &["commands", "check", "--apply"],
        ] {
            let (code, out, err) = run_with(args);
            assert_eq!(code, EXIT_USAGE, "{args:?}");
            assert!(out.is_empty(), "{args:?}: {out}");
            assert!(err.starts_with("error: "), "{args:?}: {err}");
            assert!(err.contains("Usage: rda"), "{args:?}: {err}");
        }
    }
}
