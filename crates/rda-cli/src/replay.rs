//! `rda replay summary|dump`: inspects a recording written by
//! `rda::record::Recorder`.
//!
//! The file is JSON Lines: a header line (`format`, `version`,
//! `started_at`, `keep_content`), then one entry per line, each with `at`
//! (milliseconds since the start) and `kind` (`gateway` or `rest`). The
//! tool reads it with `serde_json` alone, so it needs neither the bot nor
//! the `rda` crate, and it tolerates what the library's reader tolerates:
//! a torn last line, and keys it does not know.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;

use rda_model::timestamp::Timestamp;
use serde_json::Value;

use crate::args::Args;
use crate::{EXIT_FAILED, EXIT_OK, Streams, usage_error};

/// The help text of `rda replay`.
pub(crate) const USAGE: &str = "\
Usage: rda replay summary <FILE>
       rda replay dump <FILE> [OPTIONS]

  summary   Duration, shards, events by name, reconnects and lost
            sessions, REST calls by route and status, redaction
  dump      One line per entry, in order, optionally filtered

Options of dump:
  --kind <KIND>      Only gateway (dispatches), signal (reconnects and
                     invalid sessions) or rest entries
  --event <NAME>     Only dispatches named NAME, such as MESSAGE_CREATE
  --route <ROUTE>    Only REST calls whose route contains ROUTE
  --shard <N>        Only gateway entries of shard N
  --from <TIME>      Only entries at TIME or later (since the start:
                     1500, 1500ms, 90s, 2m or 1h)
  --to <TIME>        Only entries before TIME
  --json             Print the matching lines as they are in the file
  -h, --help         Show this help

Exit codes: 0 on success, 1 for a file that cannot be read or is no
recording, 2 for a wrong command line.";

/// The newest recording format version this tool knows.
const VERSION: u64 = 2;

/// Runs `rda replay <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let options = ["--kind", "--event", "--route", "--shard", "--from", "--to"];
    let args = match Args::parse(args, &["--json"], &options) {
        Ok(args) => args,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    if args.help {
        let _ = writeln!(streams.out, "{USAGE}");
        return EXIT_OK;
    }
    let words: Vec<String> = args
        .positionals
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let (command, file) = match words.as_slice() {
        [command, file] => (command.as_str(), file.as_str()),
        [command] if matches!(command.as_str(), "summary" | "dump") => {
            return usage_error(streams, USAGE, "missing the recording file");
        }
        [] => {
            return usage_error(
                streams,
                USAGE,
                "missing the replay command: summary or dump",
            );
        }
        [_, _, extra, ..] => {
            return usage_error(streams, USAGE, &format!("unexpected argument `{extra}`"));
        }
        [command] => (command.as_str(), ""),
    };
    let result = match command {
        "summary" => read(file).map(|recording| summary(&recording)),
        "dump" => match Filter::new(&args) {
            Ok(filter) => {
                read(file).map(|recording| dump(&recording, &filter, args.flag("--json")))
            }
            Err(message) => return usage_error(streams, USAGE, &message),
        },
        other => return usage_error(streams, USAGE, &format!("unknown replay command `{other}`")),
    };
    match result {
        Ok(text) => {
            let _ = write!(streams.out, "{text}");
            EXIT_OK
        }
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            EXIT_FAILED
        }
    }
}

/// A recording file, parsed line by line.
struct Recording {
    version: u64,
    started_at: i64,
    keep_content: bool,
    /// The entries with their original text.
    entries: Vec<(Value, String)>,
}

/// Reads the recording at `path`.
fn read(path: &str) -> Result<Recording, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("cannot read `{path}`: {error}"))?;
    parse(&text).map_err(|message| format!("`{path}` {message}"))
}

/// Parses a recording; the error says which line is wrong.
fn parse(text: &str) -> Result<Recording, String> {
    let mut lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty());
    let (_, header) = lines.next().ok_or("is empty")?;
    let header: Value = serde_json::from_str(header).map_err(|_| "is not an RDA recording")?;
    if header.get("format").and_then(Value::as_str) != Some("rda-recording") {
        return Err("is not an RDA recording".to_owned());
    }
    let version = header.get("version").and_then(Value::as_u64).unwrap_or(0);
    if !(1..=VERSION).contains(&version) {
        return Err(format!(
            "has format version {version}; this rda reads versions 1 to {VERSION}, \
             update rda-cli to read it"
        ));
    }
    let lines: Vec<(usize, &str)> = lines.collect();
    let mut entries = Vec::with_capacity(lines.len());
    for (position, (index, line)) in lines.iter().enumerate() {
        match serde_json::from_str::<Value>(line) {
            Ok(value) => entries.push((value, (*line).to_owned())),
            // A torn last line: the bot stopped while writing it.
            Err(_) if position + 1 == lines.len() => break,
            Err(error) => return Err(format!("line {}: {error}", index + 1)),
        }
    }
    Ok(Recording {
        version,
        started_at: header
            .get("started_at")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        keep_content: header.get("keep_content").and_then(Value::as_bool) == Some(true),
        entries,
    })
}

/// What an entry is.
#[derive(Debug, PartialEq, Eq)]
enum Kind<'a> {
    /// A dispatch, with its event name.
    Dispatch(&'a str),
    /// A Reconnect (opcode 7).
    Reconnect,
    /// An Invalid Session (opcode 9), with its resumable flag.
    InvalidSession(bool),
    /// A REST exchange.
    Rest,
    /// Something this tool does not know.
    Other,
}

fn kind(entry: &Value) -> Kind<'_> {
    match entry.get("kind").and_then(Value::as_str) {
        Some("rest") => Kind::Rest,
        Some("gateway") => {
            let frame = &entry["frame"];
            match frame.get("op").and_then(Value::as_u64) {
                Some(0) => Kind::Dispatch(frame.get("t").and_then(Value::as_str).unwrap_or("?")),
                Some(7) => Kind::Reconnect,
                Some(9) => {
                    Kind::InvalidSession(frame.get("d").and_then(Value::as_bool) == Some(true))
                }
                _ => Kind::Other,
            }
        }
        _ => Kind::Other,
    }
}

fn at(entry: &Value) -> u64 {
    entry.get("at").and_then(Value::as_u64).unwrap_or(0)
}

/// `METHOD /route`, or `METHOD <unknown route>`.
fn route(entry: &Value) -> String {
    format!(
        "{} {}",
        entry.get("method").and_then(Value::as_str).unwrap_or("?"),
        entry
            .get("route")
            .and_then(Value::as_str)
            .unwrap_or("<unknown route>")
    )
}

/// The status, or the transport failure, of a REST entry.
fn outcome(entry: &Value) -> String {
    match entry.get("status").and_then(Value::as_u64) {
        Some(status) => status.to_string(),
        None => entry
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("no response")
            .to_owned(),
    }
}

/// `1m 02.345s`, `12.000s`.
fn show_time(millis: u64) -> String {
    let (minutes, millis) = (millis / 60_000, millis % 60_000);
    let (seconds, millis) = (millis / 1000, millis % 1000);
    if minutes > 0 {
        format!("{minutes}m {seconds:02}.{millis:03}s")
    } else {
        format!("{seconds}.{millis:03}s")
    }
}

fn summary(recording: &Recording) -> String {
    let mut shards = BTreeSet::new();
    let mut events: BTreeMap<&str, u64> = BTreeMap::new();
    let (mut reconnects, mut resumable, mut lost) = (0, 0, 0);
    let mut routes: BTreeMap<String, u64> = BTreeMap::new();
    let mut statuses: BTreeMap<String, u64> = BTreeMap::new();
    let mut rest = 0;
    for (entry, _) in &recording.entries {
        if let Some(shard) = entry.get("shard").and_then(Value::as_u64) {
            shards.insert(shard);
        }
        match kind(entry) {
            Kind::Dispatch(event) => *events.entry(event).or_default() += 1,
            Kind::Reconnect => reconnects += 1,
            Kind::InvalidSession(true) => resumable += 1,
            Kind::InvalidSession(false) => lost += 1,
            Kind::Rest => {
                rest += 1;
                *routes.entry(route(entry)).or_default() += 1;
                *statuses.entry(outcome(entry)).or_default() += 1;
            }
            Kind::Other => {}
        }
    }
    let started = Timestamp::from_unix_millis(recording.started_at)
        .map_or_else(|| recording.started_at.to_string(), |at| at.to_string());
    let duration = recording
        .entries
        .iter()
        .map(|(entry, _)| at(entry))
        .max()
        .unwrap_or(0);
    let shards: Vec<String> = shards.iter().map(ToString::to_string).collect();
    let mut text = String::new();
    let _ = writeln!(text, "Format version  {}", recording.version);
    let _ = writeln!(text, "Started         {started}");
    let _ = writeln!(text, "Duration        {}", show_time(duration));
    let _ = writeln!(
        text,
        "Shards          {}",
        if shards.is_empty() {
            "none".to_owned()
        } else {
            shards.join(", ")
        }
    );
    let _ = writeln!(
        text,
        "Redaction       IDs remapped, names and secrets removed, message content {}",
        if recording.keep_content {
            "KEPT"
        } else {
            "replaced by placeholders"
        }
    );
    let dispatches: u64 = events.values().sum();
    let _ = writeln!(text, "\nGateway: {dispatches} dispatches");
    for (event, count) in &events {
        let _ = writeln!(text, "  {event:<40} {count:>8}");
    }
    if recording.version >= 2 {
        let _ = writeln!(
            text,
            "  Reconnects (op 7): {reconnects}; invalid sessions (op 9): {resumable} resumable, \
             {lost} not resumable (events in between were lost)"
        );
    } else {
        let _ = writeln!(
            text,
            "  (version 1 files do not record reconnects or invalid sessions)"
        );
    }
    let _ = writeln!(text, "\nREST: {rest} calls");
    for (route, count) in &routes {
        let _ = writeln!(text, "  {route:<60} {count:>6}");
    }
    if !statuses.is_empty() {
        let statuses: Vec<String> = statuses
            .iter()
            .map(|(status, count)| format!("{status} x{count}"))
            .collect();
        let _ = writeln!(text, "  Outcomes: {}", statuses.join(", "));
    }
    text
}

/// Which entries `dump` prints.
#[derive(Debug, Default)]
struct Filter {
    kind: Option<String>,
    event: Option<String>,
    route: Option<String>,
    shard: Option<u64>,
    from: Option<u64>,
    to: Option<u64>,
}

impl Filter {
    fn new(args: &Args) -> Result<Self, String> {
        let kind = args.value("--kind").map(str::to_owned);
        if let Some(kind) = &kind
            && !matches!(kind.as_str(), "gateway" | "signal" | "rest")
        {
            return Err(format!(
                "unknown kind `{kind}`: use gateway, signal or rest"
            ));
        }
        let shard = args
            .value("--shard")
            .map(|shard| {
                shard
                    .parse()
                    .map_err(|_| format!("`--shard` needs a number, not `{shard}`"))
            })
            .transpose()?;
        let time = |name| {
            args.value(name)
                .map(|value| parse_time(name, value))
                .transpose()
        };
        Ok(Self {
            kind,
            event: args.value("--event").map(str::to_owned),
            route: args.value("--route").map(str::to_owned),
            shard,
            from: time("--from")?,
            to: time("--to")?,
        })
    }

    fn matches(&self, entry: &Value) -> bool {
        let kind = kind(entry);
        let at = at(entry);
        let wanted_kind = match self.kind.as_deref() {
            Some("gateway") => matches!(kind, Kind::Dispatch(_)),
            Some("signal") => matches!(kind, Kind::Reconnect | Kind::InvalidSession(_)),
            Some("rest") => kind == Kind::Rest,
            _ => true,
        };
        let event = self
            .event
            .as_deref()
            .is_none_or(|wanted| kind == Kind::Dispatch(wanted));
        let route = self
            .route
            .as_deref()
            .is_none_or(|wanted| kind == Kind::Rest && route(entry).contains(wanted));
        let shard = self
            .shard
            .is_none_or(|wanted| entry.get("shard").and_then(Value::as_u64) == Some(wanted));
        wanted_kind
            && event
            && route
            && shard
            && self.from.is_none_or(|from| at >= from)
            && self.to.is_none_or(|to| at < to)
    }
}

/// Milliseconds from `1500`, `1500ms`, `90s`, `2m` or `1h`.
fn parse_time(name: &str, value: &str) -> Result<u64, String> {
    let (number, unit) = match value.find(|c: char| !c.is_ascii_digit()) {
        Some(index) => value.split_at(index),
        None => (value, "ms"),
    };
    let factor = match unit {
        "ms" => 1,
        "s" => 1000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => 0,
    };
    number
        .parse::<u64>()
        .ok()
        .filter(|_| factor > 0)
        .map(|number| number.saturating_mul(factor))
        .ok_or_else(|| format!("`{name}` needs a time such as 1500ms, 90s or 2m, not `{value}`"))
}

fn dump(recording: &Recording, filter: &Filter, json: bool) -> String {
    let mut text = String::new();
    for (entry, line) in recording
        .entries
        .iter()
        .filter(|(entry, _)| filter.matches(entry))
    {
        if json {
            let _ = writeln!(text, "{line}");
            continue;
        }
        let time = show_time(at(entry));
        let shard = entry.get("shard").and_then(Value::as_u64).unwrap_or(0);
        let _ = match kind(entry) {
            Kind::Dispatch(event) => {
                let seq = entry["frame"].get("s").and_then(Value::as_u64);
                let seq = seq.map_or_else(String::new, |seq| format!(" s={seq}"));
                writeln!(text, "{time:>12}  shard {shard}  {event}{seq}")
            }
            Kind::Reconnect => writeln!(text, "{time:>12}  shard {shard}  RECONNECT (op 7)"),
            Kind::InvalidSession(resumable) => writeln!(
                text,
                "{time:>12}  shard {shard}  INVALID SESSION (op 9) resumable={resumable}"
            ),
            Kind::Rest => writeln!(
                text,
                "{time:>12}  REST  {} -> {}",
                route(entry),
                outcome(entry)
            ),
            Kind::Other => writeln!(text, "{time:>12}  (unknown entry)"),
        };
    }
    text
}

#[cfg(test)]
mod tests {
    use crate::EXIT_USAGE;

    use super::*;

    const RECORDING: &str = concat!(
        r#"{"format":"rda-recording","version":2,"started_at":1767225600000,"keep_content":false}"#,
        "\n",
        r#"{"at":10,"kind":"gateway","shard":0,"frame":{"op":0,"t":"READY","s":1,"d":{}}}"#,
        "\n",
        r#"{"at":1500,"kind":"gateway","shard":1,"frame":{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{}}}"#,
        "\n",
        r#"{"at":1600,"kind":"rest","method":"POST","route":"/channels/{channel_id}/messages","request":null,"status":200,"response":null}"#,
        "\n",
        r#"{"at":2000,"kind":"gateway","shard":0,"frame":{"op":7,"d":null}}"#,
        "\n",
        r#"{"at":2100,"kind":"gateway","shard":0,"frame":{"op":9,"d":false}}"#,
        "\n",
        r#"{"at":65000,"kind":"rest","method":"GET","route":null,"request":null,"status":null,"error":"timeout","response":null}"#,
        "\n",
        r#"{"at":65100,"kind":"gateway","shard":0,"frame":{"op":0,"t":"MESS"#,
    );

    /// Runs `rda replay <args>` on a file holding `text`.
    fn run_on(name: &str, text: &str, args: &[&str]) -> (u8, String, String) {
        let path = std::env::temp_dir().join(format!(
            "rda-cli-replay-{name}-{}.jsonl",
            std::process::id()
        ));
        std::fs::write(&path, text).unwrap();
        let mut full: Vec<OsString> = Vec::new();
        for arg in args {
            if *arg == "FILE" {
                full.push(path.clone().into_os_string());
            } else {
                full.push(OsString::from(arg));
            }
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &full,
            &mut Streams {
                out: &mut out,
                err: &mut err,
            },
        );
        let _ = std::fs::remove_file(&path);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn the_summary_counts_events_signals_and_calls() {
        let (code, out, err) = run_on("summary", RECORDING, &["summary", "FILE"]);
        assert_eq!(code, EXIT_OK, "{err}");
        for expected in [
            "Format version  2",
            "Started         2026-01-01T00:00:00.000+00:00",
            "Duration        1m 05.000s",
            "Shards          0, 1",
            "message content replaced by placeholders",
            "Gateway: 2 dispatches",
            "MESSAGE_CREATE",
            "Reconnects (op 7): 1; invalid sessions (op 9): 0 resumable, 1 not resumable",
            "REST: 2 calls",
            "POST /channels/{channel_id}/messages",
            "GET <unknown route>",
            "Outcomes: 200 x1, timeout x1",
        ] {
            assert!(out.contains(expected), "missing {expected:?} in:\n{out}");
        }
    }

    #[test]
    fn the_dump_filters_by_kind_event_shard_and_time() {
        let (code, out, _) = run_on("dump", RECORDING, &["dump", "FILE"]);
        assert_eq!(code, EXIT_OK);
        assert_eq!(out.lines().count(), 6, "{out}");
        assert!(out.contains("1.500s  shard 1  MESSAGE_CREATE s=2"), "{out}");
        assert!(
            out.contains("shard 0  INVALID SESSION (op 9) resumable=false"),
            "{out}"
        );
        assert!(
            out.contains("1m 05.000s  REST  GET <unknown route> -> timeout"),
            "{out}"
        );

        let (_, out, _) = run_on("signal", RECORDING, &["dump", "FILE", "--kind", "signal"]);
        assert_eq!(out.lines().count(), 2, "{out}");
        let (_, out, _) = run_on(
            "event",
            RECORDING,
            &["dump", "FILE", "--event=READY", "--json"],
        );
        assert_eq!(
            out.trim(),
            r#"{"at":10,"kind":"gateway","shard":0,"frame":{"op":0,"t":"READY","s":1,"d":{}}}"#
        );
        let (_, out, _) = run_on("shard", RECORDING, &["dump", "FILE", "--shard", "1"]);
        assert_eq!(out.lines().count(), 1, "{out}");
        let (_, out, _) = run_on(
            "time",
            RECORDING,
            &["dump", "FILE", "--from", "1500ms", "--to", "2s"],
        );
        assert_eq!(out.lines().count(), 2, "{out}");
        let (_, out, _) = run_on(
            "route",
            RECORDING,
            &["dump", "FILE", "--route", "/channels"],
        );
        assert_eq!(out.lines().count(), 1, "{out}");
    }

    #[test]
    fn a_wrong_option_is_a_usage_error_and_a_wrong_file_a_failure() {
        let (code, _, err) = run_on("kind", RECORDING, &["dump", "FILE", "--kind", "voice"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("unknown kind `voice`"), "{err}");
        let (code, _, err) = run_on("time-bad", RECORDING, &["dump", "FILE", "--from", "soon"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("`--from` needs a time"), "{err}");
        let newer = r#"{"format":"rda-recording","version":3,"started_at":0}"#;
        let (code, _, err) = run_on("newer", newer, &["summary", "FILE"]);
        assert_eq!(code, EXIT_FAILED);
        assert!(err.contains("format version 3"), "{err}");
        let (code, _, err) = run_on("other", "{}", &["summary", "FILE"]);
        assert_eq!(code, EXIT_FAILED);
        assert!(err.contains("not an RDA recording"), "{err}");
        let (code, _, err) = run_on("none", RECORDING, &["summary"]);
        assert_eq!(code, EXIT_USAGE);
        assert!(err.contains("missing the recording file"), "{err}");
        let v1 = r#"{"format":"rda-recording","version":1,"started_at":0}"#;
        let (code, out, _) = run_on("v1", v1, &["summary", "FILE"]);
        assert_eq!(code, EXIT_OK);
        assert!(
            out.contains("version 1 files do not record reconnects"),
            "{out}"
        );
    }
}
