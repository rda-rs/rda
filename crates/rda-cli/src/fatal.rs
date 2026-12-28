//! `rda fatal`: shows and deletes the crash-loop marker a bot keeps in its
//! store after a fatal error (a rejected token, intents Discord refuses).
//!
//! While the marker is there, a start with the same token and settings
//! waits before it contacts Discord. Once the cause is fixed, `rda fatal
//! clear` lets the next start connect at once. The marker lives in the
//! bot's store, which only the bot's own code can open; like `rda jobs`,
//! the tool runs the bot's binary with `RDA_FATAL_REQUEST` naming a
//! request file and `RDA_FATAL_RESPONSE` naming the answer file, and the
//! bot's client answers without connecting to Discord.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::args::Args;
use crate::config::Settings;
use crate::dev::build::Target;
use crate::jobs::{Bot, ask};
use crate::{EXIT_FAILED, EXIT_OK, Streams, usage_error};

/// The help text of `rda fatal`.
pub(crate) const USAGE: &str = "\
Usage: rda fatal <COMMAND> [OPTIONS]

Commands:
  status  Show the fatal error marker of the bot's token: what went wrong,
          and how long a start with the same settings still waits
  clear   Delete it, so the next start connects to Discord at once

When a run stops with an error only its owner can fix (a rejected token,
privileged intents that are not enabled, a wrong shard setting), a bot
with a store records it, and a restart with the same token, intents and
shards waits before connecting: 1 minute, doubling up to 30 minutes. Fix
the cause first, then clear the marker. Gateway proxies keep the same
marker; `rda-proxy fatal clear` deletes it with the proxy's settings.

The bot is built and run with RDA_FATAL_REQUEST set: its client answers
through its own store and exits without connecting. The store must be
reachable from here. The `.env` file's variables are passed to the bot.

Options:
  --json            Print the bot's answer as JSON
  --exec <PATH>     Run this bot binary instead of building one
  --bin <NAME>      The bot's binary, if the package has several
  --package <NAME>  The bot's package, in a workspace
  --release         Build the bot in release mode
  -h, --help        Show this help

Exit codes: 0 on success, 1 when it failed or the bot reported an error, 2
for a wrong command line.";

/// What to run and how to show it.
#[derive(Debug, PartialEq, Eq)]
struct Options {
    /// The request for the bot.
    request: BTreeMap<String, String>,
    /// Print JSON instead of text.
    json: bool,
    /// A binary to run instead of building one.
    exec: Option<PathBuf>,
    target: Target,
}

/// Runs `rda fatal <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    let response = Settings::load(Path::new(".")).and_then(|settings| {
        ask(
            &Bot {
                exec: options.exec.as_deref(),
                target: &options.target,
                tool: "fatal",
            },
            &options.request,
            settings.file_vars(),
        )
    });
    match response {
        Ok(response) => show(&options, &response, streams),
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
        &["--json", "--release"],
        &["--exec", "--bin", "--package"],
    )?;
    if args.help {
        return Ok(None);
    }
    args.at_most(1)?;
    let command = args
        .positionals
        .first()
        .and_then(|arg| arg.to_str())
        .ok_or("missing the fatal command (status or clear); see --help")?;
    if !matches!(command, "status" | "clear") {
        return Err(format!("unknown fatal command `{command}`"));
    }
    Ok(Some(Options {
        request: BTreeMap::from([
            ("format".to_owned(), "1".to_owned()),
            ("op".to_owned(), command.to_owned()),
        ]),
        json: args.flag("--json"),
        exec: args.value("--exec").map(PathBuf::from),
        target: Target {
            package: args.value("--package").map(str::to_owned),
            bin: args.value("--bin").map(str::to_owned),
            release: args.flag("--release"),
        },
    }))
}

/// Prints the answer; returns the exit code.
fn show(options: &Options, response: &Value, streams: &mut Streams<'_>) -> u8 {
    if response["ok"] != Value::Bool(true) {
        let error = response["error"].as_str().unwrap_or("no error message");
        let _ = writeln!(streams.err, "error: the bot reported: {error}");
        return EXIT_FAILED;
    }
    let result = &response["result"];
    if options.json {
        let text = serde_json::to_string_pretty(result).unwrap_or_default();
        let _ = writeln!(streams.out, "{text}");
    } else {
        let _ = write!(streams.out, "{}", render(result));
    }
    EXIT_OK
}

/// The text of an answer.
fn render(result: &Value) -> String {
    if let Some(cleared) = result["cleared"].as_bool() {
        return if cleared {
            "deleted the fatal error marker; the next start connects at once\n".to_owned()
        } else {
            "there was no fatal error marker\n".to_owned()
        };
    }
    let marker = &result["marker"];
    if marker.is_null() {
        return "no fatal error marker: the next start connects at once\n".to_owned();
    }
    let count = marker["count"].as_u64().unwrap_or_default();
    let reason = marker["reason"].as_str().unwrap_or_default();
    let remaining = marker["remaining_secs"].as_u64().unwrap_or_default();
    let mut out = format!("the last run stopped with a fatal error ({count} in a row): {reason}\n");
    if marker["same_settings"] == Value::Bool(false) {
        out.push_str(
            "it was recorded with other intents or shards: a start with the bot's current \
             settings connects at once\n",
        );
    } else if remaining > 0 {
        out.push_str(&format!(
            "a start with the same settings waits {remaining} s more; fix the cause, then run \
             `rda fatal clear` to start at once\n"
        ));
    } else {
        out.push_str("the wait is over: the next start connects at once\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parse_args(args: &[&str]) -> Result<Option<Options>, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&args)
    }

    #[test]
    fn commands_become_requests() {
        let status = parse_args(&["status", "--json"]).unwrap().unwrap();
        assert_eq!(status.request["op"], "status");
        assert_eq!(status.request["format"], "1");
        assert!(status.json);
        let clear = parse_args(&["clear", "--exec", "bot"]).unwrap().unwrap();
        assert_eq!(clear.request["op"], "clear");
        assert_eq!(clear.exec, Some(PathBuf::from("bot")));
        assert!(parse_args(&["--help"]).unwrap().is_none());
    }

    #[test]
    fn wrong_command_lines_are_explained() {
        let error = |args: &[&str]| parse_args(args).unwrap_err();
        assert!(error(&[]).contains("missing the fatal command"));
        assert!(error(&["reset"]).contains("unknown fatal command"));
        assert!(error(&["status", "--shards", "2"]).contains("--shards"));
    }

    #[test]
    fn answers_are_shown_as_text() {
        assert_eq!(
            render(&json!({"marker": null})),
            "no fatal error marker: the next start connects at once\n"
        );
        let waiting = json!({"marker": {"count": 2, "recorded_at": 1, "reason": "the bot token \
            is invalid", "same_settings": true, "remaining_secs": 90}});
        assert_eq!(
            render(&waiting),
            "the last run stopped with a fatal error (2 in a row): the bot token is invalid\n\
             a start with the same settings waits 90 s more; fix the cause, then run `rda fatal \
             clear` to start at once\n"
        );
        let other = json!({"marker": {"count": 1, "recorded_at": 1, "reason": "x",
            "same_settings": false, "remaining_secs": 0}});
        assert!(render(&other).contains("other intents or shards"));
        assert_eq!(
            render(&json!({"cleared": true})),
            "deleted the fatal error marker; the next start connects at once\n"
        );
        assert_eq!(
            render(&json!({"cleared": false})),
            "there was no fatal error marker\n"
        );
    }

    #[test]
    fn a_bot_error_fails() {
        let options = parse_args(&["clear"]).unwrap().unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let response = json!({"format": 1, "ok": false, "error": "the bot has no store"});
        let code = show(
            &options,
            &response,
            &mut Streams {
                out: &mut out,
                err: &mut err,
            },
        );
        assert_eq!(code, EXIT_FAILED);
        assert_eq!(
            String::from_utf8(err).unwrap(),
            "error: the bot reported: the bot has no store\n"
        );
    }
}
