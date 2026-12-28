//! `rda dev`: rebuilds the bot when its files change and restarts it.
//!
//! The loop: watch the project ([`watch`]), build with cargo ([`build`]),
//! and on success stop the running bot gracefully and start the new
//! build ([`process`]). A failed build only prints cargo's errors; the
//! running bot keeps going, so a typo never takes the test bot offline.
//! A bot that exits on its own (a crash) is not restarted until the next
//! change, so a bot that fails at start-up does not loop.
//!
//! Restarts are cheap when the bot enables session persistence
//! (`ClientBuilder::persist_sessions` with a store on disk, as the
//! `standard` template of `rda new` does): the stopped bot saves its
//! sessions, and the new one resumes them instead of identifying, so it
//! is back within about a second, misses no event and uses none of the
//! daily session starts. The new process starts only after the old one
//! has exited, which a `LocalStore` requires (one process per file).

pub(crate) mod build;
mod process;
mod watch;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::args::Args;
use crate::config::Settings;
use crate::{EXIT_FAILED, EXIT_OK, EXIT_USAGE, Streams, usage_error};

use self::build::Target;
use self::process::{Bot, Launch};

/// The help text of `rda dev`.
pub(crate) const USAGE: &str = "\
Usage: rda dev [OPTIONS] [-- BOT_ARGS...]

Builds the bot in the current folder, runs it, and rebuilds and restarts
it whenever a source file, manifest, translation, SQL file or .env changes.
A failed build shows its errors and keeps the running bot. Variables from
.env are passed to the bot (the environment wins).

The bot is stopped gracefully before each restart. With session
persistence enabled (ClientBuilder::persist_sessions and a store on disk)
the new process resumes the sessions instead of starting new ones. Set
RDA_DEV_GUILD so the bot syncs its commands to your test server.

Options:
  --bin <NAME>            The binary to run, if the package has several
  --package <NAME>        The package to build, in a workspace
  --release               Build with optimizations
  --dry-run               Run the bot as a dry run (RDA_MODE=dry-run): it
                          reads from Discord but sends no changes
  --watch <PATH>          Also restart when this file, or a file in this
                          folder, changes; may be repeated
  --stop-timeout <SECS>   How long a stopping bot may take before it is
                          killed [default: 30]
  -h, --help              Show this help

Press Ctrl-C to stop the bot and rda dev.

Exit codes: 1 when cargo cannot be run or the settings are wrong, 2 for a
wrong command line. After a failed build it waits for the next change.";

/// The variable that selects the bot's run mode.
const MODE: &str = "RDA_MODE";
/// Its dry-run value.
const DRY_RUN: &str = "dry-run";

/// How often the files are checked for changes.
const POLL: Duration = Duration::from_millis(500);

/// How long the files must stay unchanged before a build starts, so that
/// saving several files (or a formatter run) causes one build.
const SETTLE: Duration = Duration::from_millis(300);

/// Blocks the dev loop for `duration`. `rda dev` is a synchronous
/// command-line loop on its own thread, not library code, so it sleeps
/// directly instead of going through a `Clock`.
#[allow(
    clippy::disallowed_methods,
    reason = "the polling loop of a command-line tool, not library code"
)]
pub(crate) fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

/// Whether a bot is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BotState {
    /// A bot runs.
    Running,
    /// No bot runs: none was started yet, or it exited.
    Stopped,
}

/// What to do after a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Start the new build; no bot runs.
    Start,
    /// Stop the running bot, then start the new build.
    Restart,
    /// Keep the running bot: the build failed, or nothing changed.
    Keep,
    /// No bot runs and the build failed: wait for the next change.
    Wait,
}

/// Decides what a finished build means for the bot.
///
/// `binary_changed` is whether the built binary differs from the one the
/// running bot was started from; `inputs_changed` whether a file changed
/// that the bot reads only at start (see [`is_input`]).
pub(crate) fn decide(
    build_succeeded: bool,
    binary_changed: bool,
    inputs_changed: bool,
    bot: BotState,
) -> Decision {
    match (build_succeeded, bot) {
        (false, BotState::Running) => Decision::Keep,
        (false, BotState::Stopped) => Decision::Wait,
        (true, BotState::Stopped) => Decision::Start,
        (true, BotState::Running) if binary_changed || inputs_changed => Decision::Restart,
        (true, BotState::Running) => Decision::Keep,
    }
}

/// Whether the bot reads the file `path` of the project `root` when it
/// starts, so that a change to it needs a restart although the binary stays
/// the same: the settings in `.env` and `rda.toml`, and the translations that
/// `Locales::from_dir` loads.
fn is_input(root: &Path, path: &Path) -> bool {
    let settings =
        path.parent() == Some(root) && [".env", "rda.toml"].iter().any(|name| path.ends_with(name));
    settings || path.extension().is_some_and(|extension| extension == "ftl")
}

/// The options of one `rda dev` run.
struct Options {
    target: Target,
    /// Whether the bot runs as a dry run.
    dry_run: bool,
    /// Files and folders to watch besides the usual ones.
    watch: Vec<PathBuf>,
    stop_timeout: Duration,
    bot_args: Vec<OsString>,
}

/// Runs `rda dev <args>`; returns only on a usage or start-up error.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let options = match parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    let root = Path::new(".");
    if !root.join("Cargo.toml").is_file() {
        let _ = writeln!(
            streams.err,
            "error: no Cargo.toml in the current folder; run rda dev in the bot's project \
             folder (create one with `rda new`)"
        );
        return EXIT_FAILED;
    }
    if let Some(missing) = options.watch.iter().find(|path| !path.exists()) {
        let _ = writeln!(
            streams.err,
            "error: `--watch {}`: there is no such file or folder",
            missing.display()
        );
        return EXIT_USAGE;
    }
    match Settings::load(root) {
        Ok(settings) => {
            if options.dry_run {
                if let Some(mode) = settings.get(MODE).filter(|mode| mode.trim() != DRY_RUN) {
                    let _ = writeln!(
                        streams.err,
                        "error: --dry-run conflicts with {MODE}={mode} in the environment or \
                         .env; remove one of them"
                    );
                    return EXIT_FAILED;
                }
                let _ = writeln!(
                    streams.err,
                    "[rda dev] DRY RUN: the bot reads from Discord but sends no changes"
                );
            }
            warn_about(&settings, streams);
            supervise(root, &options, settings, streams)
        }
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
        &["--release", "--dry-run"],
        &["--bin", "--package", "--stop-timeout", "--watch"],
    )?;
    if args.help {
        return Ok(None);
    }
    args.at_most(0)?;
    let stop_timeout = match args.value("--stop-timeout") {
        None => Duration::from_secs(30),
        Some(text) => text
            .parse::<u64>()
            .map(Duration::from_secs)
            .map_err(|_| format!("`--stop-timeout` takes seconds, not `{text}`"))?,
    };
    Ok(Some(Options {
        target: Target {
            package: args.value("--package").map(str::to_owned),
            bin: args.value("--bin").map(str::to_owned),
            release: args.flag("--release"),
        },
        dry_run: args.flag("--dry-run"),
        watch: args.values("--watch").map(PathBuf::from).collect(),
        stop_timeout,
        bot_args: args.rest.clone(),
    }))
}

/// Warns about settings that make the dev loop less useful.
fn warn_about(settings: &Settings, streams: &mut Streams<'_>) {
    if let Err(message) = settings.token() {
        let _ = writeln!(streams.err, "[rda dev] warning: {message}");
    }
    match settings.dev_guild() {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = writeln!(
                streams.err,
                "[rda dev] warning: RDA_DEV_GUILD is not set, so the bot syncs its commands \
                 globally; set it to a test server's ID to see changes there at once"
            );
        }
        Err(message) => {
            let _ = writeln!(streams.err, "[rda dev] warning: {message}");
        }
    }
}

/// The watch, build and restart loop. Runs until the process is
/// interrupted, or returns the code of a failure if the build cannot be started
/// at all.
fn supervise(
    root: &Path,
    options: &Options,
    mut settings: Settings,
    streams: &mut Streams<'_>,
) -> u8 {
    let cargo_args = options.target.cargo_args();
    let forced: Vec<(String, String)> = if options.dry_run {
        vec![(MODE.to_owned(), DRY_RUN.to_owned())]
    } else {
        Vec::new()
    };
    let mut bot: Option<Bot> = None;
    let mut generation = 0;
    let mut snapshot = watch::scan(root, &options.watch);
    // Stays set until a restart, so that a failed build does not lose it.
    let mut inputs_changed = false;
    let mut first = true;
    loop {
        if !first {
            pause(POLL);
            if let Some(status) = bot.as_mut().and_then(Bot::exited) {
                bot = None;
                let _ = writeln!(
                    streams.err,
                    "[rda dev] the bot exited ({status}); waiting for changes"
                );
            }
            let mut current = watch::scan(root, &options.watch);
            if watch::changes(&snapshot, &current).is_empty() {
                continue;
            }
            // Let a burst of saves settle into one build.
            loop {
                pause(SETTLE);
                let again = watch::scan(root, &options.watch);
                if again == current {
                    break;
                }
                current = again;
            }
            let changed = watch::changes(&snapshot, &current);
            snapshot = current;
            let env_changed = changed.iter().any(|path| {
                watch::ENV_FILES.iter().any(|name| path.ends_with(name))
                    && path.parent() == Some(root)
            });
            let _ = writeln!(
                streams.err,
                "[rda dev] changed: {}{}",
                changed[0]
                    .strip_prefix(root)
                    .unwrap_or(&changed[0])
                    .display(),
                match changed.len() {
                    1 => String::new(),
                    n => format!(" and {} more", n - 1),
                }
            );
            // A file the user named may be read when the bot starts too.
            inputs_changed |= env_changed
                || changed.iter().any(|path| {
                    is_input(root, path)
                        || options
                            .watch
                            .iter()
                            .any(|watched| path.starts_with(watched))
                });
            if env_changed {
                match Settings::load(root) {
                    Ok(reloaded) => settings = reloaded,
                    Err(message) => {
                        let _ = writeln!(streams.err, "[rda dev] {message}");
                    }
                }
            }
        }
        first = false;

        let _ = writeln!(streams.err, "[rda dev] building");
        let outcome = match build::run_cargo(&cargo_args) {
            Ok(outcome) => outcome,
            Err(message) => {
                let _ = writeln!(streams.err, "error: {message}");
                return EXIT_FAILED;
            }
        };
        let executable = if outcome.success {
            match build::pick(&outcome, options.target.bin.as_deref()) {
                Ok(executable) => Some(executable),
                Err(message) => {
                    let _ = writeln!(streams.err, "error: {message}");
                    return EXIT_FAILED;
                }
            }
        } else {
            None
        };
        let binary_changed = match (&executable, &bot) {
            (Some(executable), Some(running)) => process::stamp(&executable.path) != running.stamp,
            _ => true,
        };
        let state = if bot.is_some() {
            BotState::Running
        } else {
            BotState::Stopped
        };
        let decision = decide(outcome.success, binary_changed, inputs_changed, state);
        match decision {
            Decision::Keep if !outcome.success => {
                let _ = writeln!(
                    streams.err,
                    "[rda dev] the build failed; the bot keeps running the last good build"
                );
            }
            Decision::Keep => {
                let _ = writeln!(streams.err, "[rda dev] the binary did not change");
            }
            Decision::Wait => {
                let _ = writeln!(
                    streams.err,
                    "[rda dev] the build failed; waiting for changes"
                );
            }
            Decision::Start | Decision::Restart => {
                if let Some(running) = bot.take() {
                    let _ = writeln!(streams.err, "[rda dev] stopping the bot");
                    let (_, killed) = running.stop(options.stop_timeout);
                    if killed {
                        let _ = writeln!(
                            streams.err,
                            "[rda dev] the bot did not stop within {}s and was killed; it \
                             cannot resume. `Client::run` and `HttpBot::serve` stop when \
                             rda dev closes the bot's input; a bot with a shutdown future \
                             of its own waits for `rda::shutdown_signal()` in it",
                            options.stop_timeout.as_secs()
                        );
                    }
                }
                let Some(executable) = executable else {
                    continue;
                };
                if generation == 0 {
                    process::remove_old_copies(&executable.path);
                }
                generation += 1;
                let launch = Launch {
                    executable: &executable.path,
                    args: &options.bot_args,
                    vars: settings.file_vars(),
                    forced: &forced,
                    generation,
                };
                match Bot::start(&launch) {
                    Ok(started) => {
                        let _ = writeln!(streams.err, "[rda dev] started {}", executable.name);
                        bot = Some(started);
                        inputs_changed = false;
                    }
                    Err(message) => {
                        let _ = writeln!(streams.err, "[rda dev] error: {message}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_build_never_touches_the_bot() {
        for changed in [false, true] {
            assert_eq!(
                decide(false, changed, changed, BotState::Running),
                Decision::Keep
            );
            assert_eq!(
                decide(false, changed, changed, BotState::Stopped),
                Decision::Wait
            );
        }
    }

    #[test]
    fn a_good_build_restarts_only_when_something_changed() {
        assert_eq!(
            decide(true, true, false, BotState::Running),
            Decision::Restart
        );
        assert_eq!(
            decide(true, false, true, BotState::Running),
            Decision::Restart
        );
        assert_eq!(
            decide(true, false, false, BotState::Running),
            Decision::Keep
        );
        // A crashed or never started bot starts with any good build.
        assert_eq!(
            decide(true, false, false, BotState::Stopped),
            Decision::Start
        );
    }

    #[test]
    fn a_change_to_what_the_bot_reads_at_start_restarts_it() {
        let root = Path::new(".");
        for name in [".env", "rda.toml", "locales/de/main.ftl"] {
            assert!(is_input(root, &root.join(name)), "{name}");
        }
        for name in ["Cargo.toml", "src/main.rs", "crates/bot/rda.toml"] {
            assert!(!is_input(root, &root.join(name)), "{name}");
        }
    }

    #[test]
    fn options() {
        let args = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        let parsed = parse(&args(&["--bin", "bot", "--release", "--", "--verbose"]))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.target.bin.as_deref(), Some("bot"));
        assert!(parsed.target.release);
        assert_eq!(parsed.bot_args, ["--verbose"]);
        assert_eq!(parsed.stop_timeout, Duration::from_secs(30));
        assert!(!parsed.dry_run);
        assert!(parse(&args(&["--dry-run"])).unwrap().unwrap().dry_run);
        let parsed = parse(&args(&["--stop-timeout", "5"])).unwrap().unwrap();
        assert_eq!(parsed.stop_timeout, Duration::from_secs(5));
        let parsed = parse(&args(&["--watch", "words.json", "--watch=texts"]));
        let watched = [PathBuf::from("words.json"), PathBuf::from("texts")];
        assert_eq!(parsed.unwrap().unwrap().watch, watched);
        assert!(parse(&args(&["--help"])).unwrap().is_none());
        assert_eq!(
            parse(&args(&["--stop-timeout", "soon"])).err().unwrap(),
            "`--stop-timeout` takes seconds, not `soon`"
        );
        assert_eq!(
            parse(&args(&["src"])).err().unwrap(),
            "unexpected argument `src`"
        );
    }
}
