//! `rda commands diff|sync`: compares the bot's commands with the ones
//! registered on Discord, and syncs them. `rda commands check` compares
//! them with the committed `commands.lock` instead ([`check`]).
//!
//! The commands come from the bot itself ([`manifest`]). The target is
//! the development guild (`RDA_DEV_GUILD`) unless `--guild` or `--global`
//! says otherwise; a global sync is never the silent default. `sync` is
//! a dry run unless `--apply` is given, and a global `--apply` from a git
//! tree with uncommitted changes is refused (`--allow-dirty` overrides),
//! so the commands users see always match a commit.

pub(crate) mod check;
mod diff;
pub(crate) mod manifest;

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rda_http::client::Http;
use rda_http::commands::SyncError;
use rda_model::command::NormalizedCommand;
use rda_model::id::{ApplicationId, GuildId};
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

use crate::args::Args;
use crate::config::{self, Settings};
use crate::{EXIT_DRIFT, EXIT_FAILED, EXIT_OK, Streams, rest, usage_error};

use self::diff::Place;
use self::manifest::Commands;

/// The help text of `rda commands`.
pub(crate) const USAGE: &str = "\
Usage: rda commands <diff|sync> [OPTIONS]
       rda commands check [OPTIONS]

  diff   Show how the bot's commands differ from the registered ones
  sync   The same, then apply the changes with --apply (a dry run without)
  check  Compare them with commands.lock, for CI (see `check --help`)

The commands are read from the bot: it is built and run with
RDA_EXPORT_COMMANDS set, which makes it write its commands and exit
without connecting. A Cloudflare Worker has a small binary for that
(src/bin/commands.rs in the http-worker template). --from reads a saved manifest or commands.lock instead.

The target is the guild in RDA_DEV_GUILD unless --guild or --global is
given. The token comes from RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN, in
the environment or .env (.dev.vars in a Workers project).

Options:
  --guild <ID>            Sync to this guild
  --global                Sync the global commands
  --apply                 Apply the changes (sync only)
  --allow-delete          Allow removing more than 20% of the commands
  --allow-dirty           Allow a global --apply with uncommitted changes
  --from <FILE>           Read the commands from a manifest or commands.lock
  --exec <PATH>           Run this bot binary instead of building one
  --bin <NAME>            The bot's binary, if the package has several
  --package <NAME>        The bot's package, in a workspace
  --release               Build the bot in release mode
  -h, --help              Show this help

Exit codes: 0 when up to date or synced, 1 when that failed or the sync was
refused, 2 for a wrong command line, 3 when the commands differ (diff, and
sync without --apply).";

/// What to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Show the differences only.
    Diff,
    /// Show them and apply them.
    Apply,
}

/// The parsed options.
struct Options {
    mode: Mode,
    place: Option<Place>,
    allow_delete: bool,
    allow_dirty: bool,
    /// Where the bot's commands are read from.
    commands: Commands,
}

/// Runs `rda commands <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    if args.first().is_some_and(|arg| arg == "check") {
        return check::run(&args[1..], streams);
    }
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    match prepare(&options) {
        Ok((settings, place, token)) => execute(&options, &settings, place, token, streams),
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
        &[
            "--global",
            "--apply",
            "--allow-delete",
            "--allow-dirty",
            "--release",
        ],
        &["--guild", "--from", "--exec", "--bin", "--package"],
    )?;
    if args.help {
        return Ok(None);
    }
    args.at_most(1)?;
    let mode = match args.positionals.first().and_then(|arg| arg.to_str()) {
        Some("diff") if args.flag("--apply") => {
            return Err("`diff` only shows changes; use `sync --apply` to apply them".to_owned());
        }
        Some("diff") => Mode::Diff,
        Some("sync") if args.flag("--apply") => Mode::Apply,
        Some("sync") => Mode::Diff,
        Some(other) => return Err(format!("unknown commands command `{other}`")),
        None => return Err("missing the commands command: diff or sync".to_owned()),
    };
    let place = match (args.value("--guild"), args.flag("--global")) {
        (Some(_), true) => return Err("give either --guild or --global, not both".to_owned()),
        (Some(id), false) => Some(Place::Guild(
            GuildId::new(config::parse_id("--guild", id)?).ok_or("--guild: not an ID")?,
        )),
        (None, true) => Some(Place::Global),
        (None, false) => None,
    };
    Ok(Some(Options {
        mode,
        place,
        allow_delete: args.flag("--allow-delete"),
        allow_dirty: args.flag("--allow-dirty"),
        commands: Commands::from_args(&args)?,
    }))
}

/// Loads the settings and decides the target; checks the git tree for a
/// global apply.
fn prepare(options: &Options) -> Result<(Settings, Place, Token), String> {
    let settings = Settings::load(Path::new("."))?;
    let token = settings.token()?;
    let place = match options.place {
        Some(place) => place,
        None => match settings.dev_guild()? {
            Some(guild) => Place::Guild(guild),
            None => {
                return Err(format!(
                    "no target: set {} to your test server's ID, or pass --guild <ID> or \
                     --global",
                    config::DEV_GUILD
                ));
            }
        },
    };
    if place == Place::Global && options.mode == Mode::Apply && !options.allow_dirty {
        check_clean_tree()?;
    }
    Ok((settings, place, token))
}

/// Refuses a working tree with uncommitted changes. Outside a git
/// repository (or without git) there is nothing to compare, so it passes.
fn check_clean_tree() -> Result<(), String> {
    let Ok(output) = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
    else {
        return Ok(());
    };
    if !output.status.success() {
        return Ok(());
    }
    if is_dirty(&String::from_utf8_lossy(&output.stdout)) {
        return Err(
            "refusing a global sync: the git tree has uncommitted changes, so the \
                    commands users see would match no commit; commit first, or pass \
                    --allow-dirty"
                .to_owned(),
        );
    }
    Ok(())
}

/// Whether `git status --porcelain` output lists a change.
fn is_dirty(porcelain: &str) -> bool {
    porcelain.lines().any(|line| !line.trim().is_empty())
}

/// Reads the commands, compares them and applies the changes if asked.
fn execute(
    options: &Options,
    settings: &Settings,
    place: Place,
    token: Token,
    streams: &mut Streams<'_>,
) -> u8 {
    let manifest = match options.commands.load(settings.file_vars()) {
        Ok(manifest) => manifest,
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    let local = match settings.dev_guild() {
        Ok(dev_guild) => manifest.at(place, dev_guild),
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = writeln!(
                streams.err,
                "error: cannot start the async runtime: {error}"
            );
            return EXIT_FAILED;
        }
    };
    runtime.block_on(async {
        let tasks = TaskTracker::new();
        let built = Http::builder(token).build(
            &TokioRuntime::new(tasks.clone()),
            Arc::new(RealClock::new()),
        );
        // The limiter task runs as long as its handle is held.
        let (http, _limiter) = match built {
            Ok(built) => built,
            Err(error) => {
                let _ = writeln!(streams.err, "error: cannot create the HTTP client: {error}");
                return EXIT_FAILED;
            }
        };
        let application = match settings.application_id() {
            Ok(Some(application)) => application,
            Ok(None) => match http.api().get_my_application().await {
                Ok(application) => application.id,
                Err(error) => {
                    let why = rest::unread("the application", &error);
                    let _ = writeln!(streams.err, "error: {why}");
                    return EXIT_FAILED;
                }
            },
            Err(message) => {
                let _ = writeln!(streams.err, "error: {message}");
                return EXIT_FAILED;
            }
        };
        let code = compare_and_sync(&http, application, place, &local, options, streams).await;
        tasks.cancellation().cancel();
        code
    })
}

/// Compares the commands at `place` with `local`, prints the
/// differences and, in apply mode, syncs.
async fn compare_and_sync(
    http: &Http,
    application: ApplicationId,
    place: Place,
    local: &[NormalizedCommand],
    options: &Options,
    streams: &mut Streams<'_>,
) -> u8 {
    let remote = match diff::registered(http, application, place).await {
        Ok(remote) => remote,
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    let changes = diff::compare(local, &remote);
    let _ = write!(streams.out, "{}", diff::render(&place.describe(), &changes));
    let pending = changes
        .iter()
        .any(|(_, change)| *change != diff::Change::KeepEntryPoint);

    let mut sync = place.sync();
    if options.allow_delete {
        sync = sync.allow_mass_delete();
    }
    if options.mode == Mode::Diff {
        sync = sync.dry_run();
    }
    match http
        .sync_normalized_commands(application, &sync, local)
        .await
    {
        Ok(report) if options.mode == Mode::Apply => {
            if report.changed {
                let _ = writeln!(
                    streams.out,
                    "Synced: {} created, {} updated, {} removed.",
                    report.created.len(),
                    report.updated.len(),
                    report.deleted.len()
                );
            }
            EXIT_OK
        }
        Ok(_) if pending => {
            let _ = writeln!(
                streams.out,
                "Dry run: nothing was changed. Run the same command with `--apply` to apply."
            );
            EXIT_DRIFT
        }
        Ok(_) => EXIT_OK,
        Err(error @ SyncError::MassDelete { .. }) => {
            let _ = writeln!(
                streams.err,
                "error: {error} (pass --allow-delete if this is intended)"
            );
            EXIT_FAILED
        }
        Err(SyncError::EmptyLocal { registered, .. }) => {
            let _ = writeln!(
                streams.err,
                "error: refusing to remove every registered command ({registered}): the bot has \
                 none here. Check that its code adds them, such as with `.commands(..)` on the \
                 client. This tool does not remove all commands; to do that on purpose, call \
                 `Http::clear_commands` in the bot"
            );
            EXIT_FAILED
        }
        Err(error) => {
            let _ = writeln!(streams.err, "error: {error}");
            EXIT_FAILED
        }
    }
}

#[cfg(test)]
mod tests;
