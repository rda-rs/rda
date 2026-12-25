//! `rda jobs`: lists, inspects, retries, cancels and purges the bot's
//! durable jobs, and shows queue counts and bulk job progress.
//!
//! The jobs live in the bot's store (Redis, Postgres, a local file or
//! another backend), under the bot's queue names and in the bot's saved
//! job format, all of which the bot's own code defines. So the tool does
//! not open the store itself: it runs the bot's binary with
//! `RDA_JOBS_REQUEST` naming a request file and `RDA_JOBS_RESPONSE` naming
//! the answer file. The bot's client answers through its job management
//! API and exits without connecting to Discord. The binary is built with
//! cargo, or given with `--exec` (a deployed build, run where it can reach
//! the store).

mod render;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::args::Args;
use crate::commands::manifest;
use crate::config::Settings;
use crate::dev::build::{self, Target};
use crate::{EXIT_FAILED, EXIT_OK, EXIT_USAGE, Streams, usage_error};

/// The help text of `rda jobs`.
pub(crate) const USAGE: &str = "\
Usage: rda jobs <COMMAND> [OPTIONS]

Commands:
  stats             Count the scheduled, due, running and dead jobs per queue
  ls                List waiting and running jobs
  dead              List dead jobs (out of attempts, given up, unreadable)
  progress          List bulk jobs with their progress
  inspect <ID>      Show one job with its payload and errors
  retry <ID>        Put a dead job back on its queue; with --from-start
                    without its checkpoint, so it runs from its beginning
  retry --all       Put every dead job (of --name, that died within
                    --newer-than) back
  cancel <ID>       Remove a waiting job; a running one finishes, unretried
  delete <ID>       Delete a dead job
  purge --older-than <AGE>
                    Delete the dead jobs that died more than AGE ago

The bot is built and run with RDA_JOBS_REQUEST set: its client answers
through its own store and job types and exits without connecting. The
store must be reachable from here, and a local store file must not be
open in a running bot. The `.env` file's variables are passed to the bot.

Options:
  --queue <NAME>          Only this queue (stats, ls, dead, progress)
  --name <JOB>            Only jobs of this type (ls, dead, progress, retry --all)
  --state <STATE>         scheduled, due or running (ls)
  --limit <N>             At most N jobs per page, 1 to 1000 (default 50)
  --after <ID>            Start the page after this job ID
  --older-than <AGE>      Age for purge, such as 90s, 30m, 12h or 7d
  --newer-than <AGE>      Only jobs that died within AGE (retry --all)
  --shards <N>            The bot's shard count, for shard-affine queues
  --json                  Print the bot's answer as JSON
  --exec <PATH>           Run this bot binary instead of building one
  --bin <NAME>            The bot's binary, if the package has several
  --package <NAME>        The bot's package, in a workspace
  --release               Build the bot in release mode
  -h, --help              Show this help

Exit codes: 0 on success, 1 when the job was not found or the bot reported
an error, 2 for usage or setup errors.";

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

/// Runs `rda jobs <args>` and returns the exit code.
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
                tool: "jobs",
            },
            &options.request,
            settings.file_vars(),
        )
    });
    let response = match response {
        Ok(response) => response,
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_USAGE;
        }
    };
    show(&options, &response, streams)
}

/// Parses the options; `None` for `--help`.
fn parse(args: &[OsString]) -> Result<Option<Options>, String> {
    let args = Args::parse(
        args,
        &["--all", "--from-start", "--json", "--release"],
        &[
            "--queue",
            "--name",
            "--state",
            "--limit",
            "--after",
            "--older-than",
            "--newer-than",
            "--shards",
            "--exec",
            "--bin",
            "--package",
        ],
    )?;
    if args.help {
        return Ok(None);
    }
    args.at_most(2)?;
    let positional = |index: usize| args.positionals.get(index).and_then(|arg| arg.to_str());
    let command = positional(0).ok_or("missing the jobs command; see --help")?;
    let mut request = BTreeMap::new();
    request.insert("format".to_owned(), "1".to_owned());
    let mut put = |key: &str, value: &str| {
        request.insert(key.to_owned(), value.to_owned());
    };
    // Which options a command takes besides the shared ones.
    let (op, takes_id, allowed): (&str, bool, &[&str]) = match command {
        "stats" => ("stats", false, &["--queue"]),
        "ls" | "list" => (
            "list",
            false,
            &["--queue", "--name", "--state", "--limit", "--after"],
        ),
        "dead" => ("dead", false, &["--queue", "--name", "--limit", "--after"]),
        "progress" => ("list", false, &["--queue", "--name", "--limit", "--after"]),
        "inspect" => ("inspect", true, &[]),
        "retry" if args.flag("--all") => ("retry_all", false, &["--name", "--all", "--newer-than"]),
        "retry" => ("retry", true, &["--from-start"]),
        "cancel" => ("cancel", true, &[]),
        "delete" => ("delete", true, &[]),
        "purge" => ("purge", false, &["--older-than"]),
        other => return Err(format!("unknown jobs command `{other}`")),
    };
    put("op", op);
    for option in [
        "--queue",
        "--name",
        "--state",
        "--limit",
        "--after",
        "--older-than",
        "--newer-than",
    ] {
        let given = args.value(option).is_some();
        if given && !allowed.contains(&option) {
            return Err(format!("`{command}` does not take {option}"));
        }
    }
    for flag in ["--all", "--from-start"] {
        if args.flag(flag) && !allowed.contains(&flag) {
            return Err(format!("`{command}` does not take {flag}"));
        }
    }
    if args.flag("--from-start") {
        put("from_start", "1");
    }
    match (takes_id, positional(1)) {
        (true, Some(id)) => put("id", &number("the job ID", id)?.to_string()),
        (true, None) => return Err(format!("`{command}` needs a job ID")),
        (false, Some(extra)) => return Err(format!("unexpected argument `{extra}`")),
        (false, None) => {}
    }
    for (option, key) in [("--queue", "queue"), ("--name", "name")] {
        if let Some(value) = args.value(option) {
            put(key, value);
        }
    }
    if let Some(state) = args.value("--state") {
        if !matches!(state, "scheduled" | "due" | "running") {
            return Err(format!(
                "--state: `{state}` is not scheduled, due or running"
            ));
        }
        put("state", state);
    }
    let limit = args
        .value("--limit")
        .map_or(Ok(50), |limit| number("--limit", limit))?;
    if !(1..=1000).contains(&limit) {
        return Err("--limit: give 1 to 1000".to_owned());
    }
    if matches!(op, "list" | "dead") {
        put("limit", &limit.to_string());
    }
    if let Some(after) = args.value("--after") {
        put("after", &number("--after", after)?.to_string());
    }
    if let Some(shards) = args.value("--shards") {
        put("shards", &number("--shards", shards)?.to_string());
    }
    if op == "purge" {
        let age = args
            .value("--older-than")
            .ok_or("`purge` needs --older-than <AGE>, such as 7d")?;
        put(
            "older_than_secs",
            &age_secs("--older-than", age)?.to_string(),
        );
    }
    if let Some(age) = args.value("--newer-than") {
        put(
            "died_within_secs",
            &age_secs("--newer-than", age)?.to_string(),
        );
    }
    if command == "progress" {
        // Marks the listing as a progress view for the output; the bot
        // ignores keys it does not know.
        put("view", "progress");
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

/// Parses a whole number for `what`.
fn number(what: &str, text: &str) -> Result<u64, String> {
    text.parse()
        .map_err(|_| format!("{what}: `{text}` is not a whole number"))
}

/// Parses the age given to `option`, such as `90s`, `30m`, `12h` or `7d`,
/// into seconds.
fn age_secs(option: &str, text: &str) -> Result<u64, String> {
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (count, unit) = text.split_at(split);
    let unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => {
            return Err(format!(
                "{option}: `{text}` is not an age such as 90s, 30m, 12h or 7d"
            ));
        }
    };
    number(option, count)?
        .checked_mul(unit)
        .ok_or_else(|| format!("{option}: `{text}` is too large"))
}

/// The bot binary a tool request goes to.
pub(crate) struct Bot<'a> {
    /// A binary to run instead of building one.
    pub(crate) exec: Option<&'a Path>,
    pub(crate) target: &'a Target,
    /// The tool, as in `rda <tool>`: names the environment variables
    /// (`RDA_<TOOL>_REQUEST`, `RDA_<TOOL>_RESPONSE`) and the messages.
    pub(crate) tool: &'static str,
}

/// Runs the bot with `request` (written to the file named by
/// `RDA_<TOOL>_REQUEST`) and returns its answer (read from the file named
/// by `RDA_<TOOL>_RESPONSE`), with its format checked.
pub(crate) fn ask(
    bot: &Bot<'_>,
    request: &BTreeMap<String, String>,
    vars: &[(String, String)],
) -> Result<Value, String> {
    let executable = match bot.exec {
        Some(path) => path.to_owned(),
        None => {
            let outcome = build::run_cargo(&bot.target.cargo_args())?;
            if !outcome.success {
                return Err("the build failed; fix the errors above and try again".to_owned());
            }
            build::pick(&outcome, bot.target.bin.as_deref())?.path
        }
    };
    let upper = bot.tool.to_ascii_uppercase();
    let (request_env, response_env) = (
        format!("RDA_{upper}_REQUEST"),
        format!("RDA_{upper}_RESPONSE"),
    );
    let dir = private_dir(bot.tool)?;
    let request_path = dir.join("request.json");
    let response_path = dir.join("response.json");
    let result = (|| {
        let request = serde_json::to_string(request).map_err(|error| error.to_string())?;
        std::fs::write(&request_path, request)
            .map_err(|error| format!("cannot write {}: {error}", request_path.display()))?;
        let finished = manifest::run_hooked(
            &executable,
            &[
                (request_env.as_str(), request_path.as_os_str()),
                (response_env.as_str(), response_path.as_os_str()),
            ],
            vars,
        )?;
        match std::fs::read_to_string(&response_path) {
            Ok(text) => parse_response(&text),
            Err(_) => Err(not_answered(&executable, finished, bot.tool)),
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Creates a new folder for the files of one request, which can hold job
/// payloads. The system's temporary folder is shared, so on Unix only this
/// user may open the new folder, and one that already exists is never used:
/// somebody else may have made it.
fn private_dir(tool: &str) -> Result<PathBuf, String> {
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
    };
    let (parent, process) = (std::env::temp_dir(), std::process::id());
    let mut attempt = 0;
    loop {
        let dir = parent.join(format!("rda-{tool}-{process}-{attempt}"));
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 100 => {
                attempt += 1;
            }
            Err(error) => return Err(format!("cannot create {}: {error}", dir.display())),
        }
    }
}

/// Checks the answer's format and returns it.
pub(crate) fn parse_response(text: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("the bot's answer is not valid JSON: {error}"))?;
    match value["format"].as_u64() {
        Some(1) => Ok(value),
        Some(other) => Err(format!(
            "the bot answered in format {other}, this tool reads format 1; use the rda \
             tool of the bot's RDA version"
        )),
        None => Err("the bot's answer has no `format`".to_owned()),
    }
}

/// Explains a bot run that wrote no answer to `rda <tool>`.
fn not_answered(executable: &Path, finished: bool, tool: &str) -> String {
    let what = if finished {
        format!("`{}` exited without answering", executable.display())
    } else {
        format!(
            "`{}` did not answer within {}s and was stopped",
            executable.display(),
            manifest::EXPORT_TIMEOUT.as_secs()
        )
    };
    format!(
        "{what}. The bot answers when it calls `run` (or `run_until`, `run_with_http`) on \
         its client, so the code before it must succeed: check the errors above (an \
         unreachable store, or a local store file a running bot holds, are common causes). \
         Bots built with an RDA version without `rda {tool}` support stop without answering"
    )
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
    let op = options.request.get("op").map_or("", String::as_str);
    let progress = options.request.contains_key("view");
    let (text, found) = render::render(op, progress, result);
    let _ = write!(streams.out, "{text}");
    if found { EXIT_OK } else { EXIT_FAILED }
}

#[cfg(test)]
mod tests;
