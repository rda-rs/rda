//! `rda i18n`: tools for Fluent translation files.
//!
//! `rda i18n check [DIR]` checks a folder laid out as
//! `<DIR>/<discord-locale>/*.ftl`, the layout the bot loads, and reports
//! what would break or fall back at run time. It is meant for CI: the
//! compile-time `i18n!` macro already refuses keys missing from the
//! default locale, and this report also covers the other languages.
//!
//! Errors (exit code 1):
//!
//! - a file that is not valid Fluent, with its file and line;
//! - a folder that is not named after a Discord locale;
//! - no folder for the default locale;
//! - a message or term defined twice in one locale;
//! - a key that a translation has but the default locale does not;
//! - a `$variable` that a translation uses but the default text does not
//!   (callers pass the default text's variables only).
//!
//! Warnings (exit code 0; errors with `--strict`):
//!
//! - a key of the default locale that a translation lacks;
//! - an `.ftl` file directly in `<DIR>`, which the bot does not load.
//!
//! Command keys (`cmd-...`, `user-cmd-...`, `msg-cmd-...`,
//! `entry-cmd-...`) need not be in the default locale, since the
//! default command texts are written in code; a command key that one
//! translation has is expected in every other translation.

mod check;
mod output;
mod scan;

use std::ffi::OsString;
use std::path::PathBuf;

use crate::{EXIT_FAILED, EXIT_OK, EXIT_USAGE, Streams};

/// The help text of `rda i18n`.
pub(crate) const USAGE: &str = "\
Usage: rda i18n check [DIR] [OPTIONS]

Checks the Fluent translation files in DIR (default: locales), laid out as
DIR/<discord-locale>/*.ftl, against the default locale.

Errors: invalid Fluent, folders that are not Discord locales, a missing
default locale folder, duplicate keys, keys or $variables that the default
locale does not have. Warnings: keys missing from a translation, .ftl files
outside a locale folder.

Options:
  --default <LOCALE>    The locale every key must exist in [default: en-US]
  --strict              Warnings are errors too
  --format <FORMAT>     Output format: text or json [default: text]
  -h, --help            Show this help

Exit codes: 0 when there are no errors (warnings are fine), 1 when there
are errors or DIR cannot be read, 2 for a wrong command line.";

/// The output format of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Text,
    Json,
}

/// Runs `rda i18n <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    match args.first().and_then(|arg| arg.to_str()) {
        Some("check") => check_command(&args[1..], streams),
        Some("help" | "-h" | "--help") => {
            let _ = writeln!(streams.out, "{USAGE}");
            EXIT_OK
        }
        Some(other) => usage_error(streams, &format!("unknown i18n command `{other}`")),
        None if args.is_empty() => usage_error(streams, "missing i18n command"),
        None => usage_error(streams, "unknown i18n command"),
    }
}

/// Parses the arguments of `rda i18n check`, runs it and prints the
/// report.
fn check_command(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let mut dir: Option<PathBuf> = None;
    let mut default_locale = "en-US".to_owned();
    let mut strict = false;
    let mut format = Format::Text;
    let mut options_done = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let text = arg.to_str();
        if !options_done && let Some(text) = text.filter(|text| text.starts_with('-')) {
            let (name, inline) = match text.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (text, None),
            };
            // An option's value is either `--name=value` or the next
            // argument.
            let mut value = || {
                inline
                    .clone()
                    .or_else(|| args.next().map(|next| next.to_string_lossy().into_owned()))
            };
            match name {
                "-h" | "--help" => {
                    let _ = writeln!(streams.out, "{USAGE}");
                    return EXIT_OK;
                }
                "--" => options_done = true,
                "--strict" if inline.is_none() => strict = true,
                "--default" => match value() {
                    Some(locale) => default_locale = locale,
                    None => return usage_error(streams, "`--default` needs a locale"),
                },
                "--format" => match value().as_deref() {
                    Some("text") => format = Format::Text,
                    Some("json") => format = Format::Json,
                    Some(other) => {
                        return usage_error(
                            streams,
                            &format!("unknown format `{other}`; use `text` or `json`"),
                        );
                    }
                    None => return usage_error(streams, "`--format` needs `text` or `json`"),
                },
                _ => return usage_error(streams, &format!("unknown option `{text}`")),
            }
            continue;
        }
        if dir.is_some() {
            return usage_error(
                streams,
                &format!(
                    "only one DIR is allowed, got `{}` too",
                    arg.to_string_lossy()
                ),
            );
        }
        dir = Some(PathBuf::from(arg));
    }

    let options = check::Options {
        dir: dir.unwrap_or_else(|| PathBuf::from("locales")),
        default_locale,
        strict,
    };
    match check::check(&options) {
        Ok(report) => {
            let rendered = match format {
                Format::Text => output::text(&report),
                Format::Json => output::json(&report),
            };
            let _ = streams.out.write_all(rendered.as_bytes());
            if report.passed() {
                EXIT_OK
            } else {
                EXIT_FAILED
            }
        }
        Err(error @ check::CheckError::UnknownDefault(_)) => {
            usage_error(streams, &error.to_string())
        }
        Err(error) => {
            let _ = writeln!(streams.err, "error: {error}");
            EXIT_FAILED
        }
    }
}

/// Prints `message` and the help text to the error stream; returns the
/// usage exit code.
fn usage_error(streams: &mut Streams<'_>, message: &str) -> u8 {
    let _ = writeln!(streams.err, "error: {message}\n\n{USAGE}");
    EXIT_USAGE
}
