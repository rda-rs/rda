//! `rda reshard`: shows the shard generation of a bot whose shard ranges
//! run in several processes on a shared store, and asks those processes
//! to move to a new shard count.
//!
//! The generation record lives in the bot's store, which only the bot's
//! own code can open; like `rda jobs`, the tool runs the bot's binary with
//! `RDA_RESHARD_REQUEST` naming a request file and `RDA_RESHARD_RESPONSE`
//! naming the answer file, and the bot's client answers without
//! connecting to Discord.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::args::Args;
use crate::config::Settings;
use crate::dev::build::Target;
use crate::jobs::{Bot, ask};
use crate::{EXIT_FAILED, EXIT_OK, EXIT_USAGE, Streams, usage_error};

/// The help text of `rda reshard`.
pub(crate) const USAGE: &str = "\
Usage: rda reshard <COMMAND> [OPTIONS]

Commands:
  status               Show the shard generation the bot's processes run,
                       and the one being prepared
  request --shards <N> Ask the processes to move to N shards: each starts
                       its share of the new generation next to the old one
                       and they cut over together once every new shard is
                       connected

Only processes that run shard ranges (`shards(..)`) on a shared store
(Redis or Postgres) reshard together, gateway proxies included. They also
ask for a new generation themselves when Discord requires more shards; a
request by hand is for growing ahead of that.

Every new shard identifies, so a request is refused unless the bot's
shared session start count (kept in its store by the running processes)
leaves N starts plus the reserve for single shards, or when no count is
known. --force requests anyway.

The bot is built and run with RDA_RESHARD_REQUEST set: its client answers
through its own store and exits without connecting. The store must be
reachable from here. The `.env` file's variables are passed to the bot.

Options:
  --shards <N>      The new shard count (request)
  --force           Skip the session start check (request)
  --json            Print the bot's answer as JSON
  --exec <PATH>     Run this bot binary instead of building one
  --bin <NAME>      The bot's binary, if the package has several
  --package <NAME>  The bot's package, in a workspace
  --release         Build the bot in release mode
  -h, --help        Show this help

Exit codes: 0 on success, 1 when the bot reported an error (or the request
was not written), 2 for usage or setup errors.";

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

/// Runs `rda reshard <args>` and returns the exit code.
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
                tool: "reshard",
            },
            &options.request,
            settings.file_vars(),
        )
    });
    match response {
        Ok(response) => show(&options, &response, streams),
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            EXIT_USAGE
        }
    }
}

/// Parses the options; `None` for `--help`.
fn parse(args: &[OsString]) -> Result<Option<Options>, String> {
    let args = Args::parse(
        args,
        &["--json", "--release", "--force"],
        &["--shards", "--exec", "--bin", "--package"],
    )?;
    if args.help {
        return Ok(None);
    }
    args.at_most(1)?;
    let command = args
        .positionals
        .first()
        .and_then(|arg| arg.to_str())
        .ok_or("missing the reshard command; see --help")?;
    let mut request = BTreeMap::from([("format".to_owned(), "1".to_owned())]);
    match command {
        "status" => {
            if args.value("--shards").is_some() {
                return Err("`status` does not take --shards".to_owned());
            }
            if args.flag("--force") {
                return Err("`status` does not take --force".to_owned());
            }
            request.insert("op".to_owned(), "status".to_owned());
        }
        "request" => {
            let shards = args
                .value("--shards")
                .ok_or("`request` needs --shards <N>, the new shard count")?;
            match shards.parse::<u32>() {
                Ok(count) if count > 0 => {}
                _ => {
                    return Err(format!(
                        "--shards: `{shards}` is not a positive shard count"
                    ));
                }
            }
            request.insert("op".to_owned(), "request".to_owned());
            request.insert("shards".to_owned(), shards.to_owned());
            if args.flag("--force") {
                request.insert("force".to_owned(), "1".to_owned());
            }
        }
        other => return Err(format!("unknown reshard command `{other}`")),
    }
    Ok(Some(Options {
        request,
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
        return EXIT_OK;
    }
    let _ = write!(streams.out, "{}", render(result));
    if result["requested"] == Value::Bool(false) {
        let _ = writeln!(
            streams.err,
            "error: the request was not written: the record changed meanwhile (see above)"
        );
        return EXIT_FAILED;
    }
    EXIT_OK
}

/// The text of a generation record.
fn render(record: &Value) -> String {
    let number = |value: &Value| value.as_u64().unwrap_or_default();
    let mut out = format!(
        "generation {}: {} shards\n",
        number(&record["generation"]),
        number(&record["total"])
    );
    let next = &record["next"];
    if next.is_null() {
        out.push_str("no generation is being prepared\n");
    } else {
        let deadline = next["deadline"].as_i64().unwrap_or_default();
        let requested = next["requested_at"].as_i64().unwrap_or_default();
        out.push_str(&format!(
            "preparing generation {}: {} shards, {} ready; given up {} s after the request \
             unless every shard is ready\n",
            number(&next["generation"]),
            number(&next["total"]),
            number(&next["ready_shards"]),
            (deadline - requested).max(0) / 1000
        ));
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
    fn commands_and_options_become_requests() {
        let status = parse_args(&["status"]).unwrap().unwrap();
        assert_eq!(status.request["op"], "status");
        assert!(!status.request.contains_key("shards"));
        let request = parse_args(&["request", "--shards", "12", "--json"])
            .unwrap()
            .unwrap();
        assert_eq!(request.request["op"], "request");
        assert_eq!(request.request["shards"], "12");
        assert_eq!(request.request["format"], "1");
        assert!(!request.request.contains_key("force"));
        assert!(request.json);
        let forced = parse_args(&["request", "--shards", "12", "--force"])
            .unwrap()
            .unwrap();
        assert_eq!(forced.request["force"], "1");
        assert!(parse_args(&["--help"]).unwrap().is_none());
    }

    #[test]
    fn wrong_command_lines_are_explained() {
        let error = |args: &[&str]| parse_args(args).unwrap_err();
        assert!(error(&["request"]).contains("needs --shards"));
        assert!(error(&["request", "--shards", "0"]).contains("not a positive"));
        assert!(error(&["status", "--shards", "4"]).contains("does not take"));
        assert!(error(&["status", "--force"]).contains("does not take --force"));
        assert!(error(&["grow"]).contains("unknown reshard command"));
        assert!(error(&[]).contains("missing the reshard command"));
    }

    #[test]
    fn records_are_shown_as_text() {
        assert_eq!(
            render(&json!({"generation": 0, "total": 2, "next": null})),
            "generation 0: 2 shards\nno generation is being prepared\n"
        );
        let preparing = json!({
            "generation": 1, "total": 2,
            "next": {"generation": 2, "total": 4, "requested_at": 1_000,
                     "deadline": 81_000, "ready_shards": 1},
            "requested": true
        });
        assert_eq!(
            render(&preparing),
            "generation 1: 2 shards\npreparing generation 2: 4 shards, 1 ready; given up 80 s \
             after the request unless every shard is ready\n"
        );
    }

    #[test]
    fn a_request_that_was_not_written_fails() {
        let options = parse_args(&["request", "--shards", "4"]).unwrap().unwrap();
        let mut out = Vec::new();
        let mut err = Vec::new();
        let response = json!({"format": 1, "ok": true, "result": {
            "generation": 3, "total": 4, "next": null, "requested": false}});
        let code = show(
            &options,
            &response,
            &mut Streams {
                out: &mut out,
                err: &mut err,
            },
        );
        assert_eq!(code, EXIT_FAILED);
        assert!(String::from_utf8(err).unwrap().contains("not written"));
        let response = json!({"format": 1, "ok": false, "error": "the bot has no store"});
        let mut err = Vec::new();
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
