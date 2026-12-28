//! The bot process of `rda dev`: starting it from a copy of the build,
//! and stopping it gracefully.
//!
//! The bot runs from a copy of the built binary, because Windows does not
//! let the linker replace an executable that is running: with a copy,
//! the next `cargo build` can finish while the bot keeps running, and a
//! failed build leaves the running bot untouched.
//!
//! The bot is stopped by closing its standard input: the bot's client
//! sees `RDA_STOP_ON_STDIN_EOF` and shuts down as on Ctrl-C, saving its
//! sessions, which works the same on every platform. If it has not exited
//! after the stop timeout, it is killed.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::time::{Duration, SystemTime};

/// The variable that makes the bot's client stop when its standard input
/// ends; the `rda` crate reads it.
pub(crate) const STOP_ON_STDIN_EOF: &str = "RDA_STOP_ON_STDIN_EOF";

/// How often a stopping bot is checked for having exited.
const STOP_CHECK: Duration = Duration::from_millis(50);

/// The folder, next to the built binary, that holds the running copies.
const COPIES: &str = "rda-dev";

/// Identifies one build of a binary: its size and modification time.
pub(crate) type Stamp = (u64, Option<SystemTime>);

/// The stamp of the file at `path`, `None` when it cannot be read.
pub(crate) fn stamp(path: &Path) -> Option<Stamp> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.len(), metadata.modified().ok()))
}

/// A running bot.
pub(crate) struct Bot {
    child: Child,
    /// Held open while the bot runs; dropping it asks the bot to stop.
    stdin: Option<ChildStdin>,
    copy: PathBuf,
    /// The stamp of the binary the copy was made from.
    pub(crate) stamp: Option<Stamp>,
}

/// How to start the bot.
pub(crate) struct Launch<'a> {
    /// The built binary.
    pub(crate) executable: &'a Path,
    /// Arguments for the bot.
    pub(crate) args: &'a [OsString],
    /// Variables to set for the bot (from `.env`), unless the environment
    /// already sets them.
    pub(crate) vars: &'a [(String, String)],
    /// Variables to set for the bot whatever the environment says (from
    /// options such as `--dry-run`).
    pub(crate) forced: &'a [(String, String)],
    /// A number that makes the copy's name unique.
    pub(crate) generation: u64,
}

/// Removes the copies earlier runs left next to `executable`. Copies of a
/// bot that is still running (another `rda dev`) cannot be removed on
/// Windows and are skipped.
pub(crate) fn remove_old_copies(executable: &Path) {
    if let Some(dir) = executable.parent().map(|dir| dir.join(COPIES))
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The path of the copy of `executable` for one start.
pub(crate) fn copy_path(executable: &Path, generation: u64) -> PathBuf {
    let stem = executable
        .file_stem()
        .map_or_else(|| "bot".into(), |stem| stem.to_string_lossy().into_owned());
    // Two `rda dev` for one bot must not want the same file: Windows does not
    // let a program that runs be replaced.
    let mut name = format!("{stem}-{}-{generation}", std::process::id());
    if let Some(extension) = executable.extension() {
        name.push('.');
        name.push_str(&extension.to_string_lossy());
    }
    executable
        .parent()
        .unwrap_or(Path::new("."))
        .join(COPIES)
        .join(name)
}

impl Bot {
    /// Copies the binary and starts the copy, with standard input piped
    /// and standard output and error going to the terminal.
    ///
    /// # Errors
    ///
    /// A message when the copy or the start fails.
    pub(crate) fn start(launch: &Launch<'_>) -> Result<Self, String> {
        let copy = copy_path(launch.executable, launch.generation);
        if let Some(dir) = copy.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        }
        std::fs::copy(launch.executable, &copy).map_err(|error| {
            format!(
                "cannot copy {} to {}: {error}",
                launch.executable.display(),
                copy.display()
            )
        })?;
        let mut command = Command::new(&copy);
        command
            .args(launch.args)
            .env(STOP_ON_STDIN_EOF, "1")
            .stdin(Stdio::piped());
        for (name, value) in launch.vars {
            if std::env::var_os(name).is_none() {
                command.env(name, value);
            }
        }
        command.envs(launch.forced.iter().map(|(name, value)| (name, value)));
        let mut child = command.spawn().map_err(|error| {
            let _ = std::fs::remove_file(&copy);
            format!("cannot start {}: {error}", copy.display())
        })?;
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            copy,
            stamp: stamp(launch.executable),
        })
    }

    /// The bot's exit status if it has exited (crashed or stopped on its
    /// own); its copy is removed then.
    pub(crate) fn exited(&mut self) -> Option<ExitStatus> {
        let status = self.child.try_wait().ok().flatten()?;
        let _ = std::fs::remove_file(&self.copy);
        Some(status)
    }

    /// Stops the bot: closes its standard input, waits up to `timeout`
    /// for it to exit, then kills it. Returns its exit status (`None` if
    /// it could not be read) and whether it had to be killed.
    pub(crate) fn stop(mut self, timeout: Duration) -> (Option<ExitStatus>, bool) {
        drop(self.stdin.take());
        // Counted checks instead of a deadline: precise enough for a
        // timeout in seconds, and no clock reads.
        let checks = timeout.as_millis() / STOP_CHECK.as_millis();
        let mut killed = false;
        let mut waited = 0;
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if waited < checks => {
                    waited += 1;
                    super::pause(STOP_CHECK);
                }
                Ok(None) => {
                    killed = true;
                    let _ = self.child.kill();
                    break self.child.wait().ok();
                }
                Err(_) => break None,
            }
        };
        let _ = std::fs::remove_file(&self.copy);
        (status, killed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_live_next_to_the_build_with_a_unique_name() {
        let dir = Path::new("target").join("debug");
        let own = std::process::id();
        assert_eq!(
            copy_path(&dir.join("my-bot.exe"), 3),
            dir.join("rda-dev").join(format!("my-bot-{own}-3.exe"))
        );
        assert_eq!(
            copy_path(&dir.join("my-bot"), 4),
            dir.join("rda-dev").join(format!("my-bot-{own}-4"))
        );
    }

    /// `sort` reads its input to the end before it exits, on every
    /// platform: a stand-in for a bot that stops when its input closes.
    ///
    /// A `sort` that is a symbolic link is skipped: it usually points
    /// into a multi-call binary (BusyBox, uutils coreutils) that picks
    /// the tool from its own file name, and the renamed copy the test
    /// runs would then not be `sort`.
    fn find_sort() -> Option<PathBuf> {
        let names = ["sort.exe", "sort"];
        std::env::split_paths(&std::env::var_os("PATH")?)
            .flat_map(|dir| names.map(|name| dir.join(name)))
            .find(|path| {
                std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
            })
    }

    #[test]
    fn closing_the_input_stops_the_bot_and_removes_the_copy() {
        let sort = find_sort();
        // Only a linked `sort` is no reason to fail; Windows has none.
        if cfg!(windows) {
            assert!(sort.is_some(), "`sort.exe` is part of Windows");
        }
        let Some(sort) = sort else {
            return;
        };
        // Copies go next to the binary: use a private folder for them,
        // one per test process, since Windows may still hold a file the
        // previous run copied (a virus scan of a new executable) and then
        // refuses to overwrite it.
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join(format!("rda-dev-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let executable = dir.join(sort.file_name().unwrap());
        std::fs::copy(&sort, &executable).unwrap();

        let mut bot = Bot::start(&Launch {
            executable: &executable,
            args: &[],
            vars: &[("RDA_DEV_TEST".into(), "1".into())],
            forced: &[],
            generation: 1,
        })
        .unwrap();
        assert!(bot.copy.is_file());
        assert_eq!(bot.stamp, stamp(&executable));
        assert!(bot.exited().is_none(), "it waits for its input");
        let copy = bot.copy.clone();
        let (status, killed) = bot.stop(Duration::from_secs(10));
        assert!(!killed);
        assert!(status.unwrap().success());
        assert!(!copy.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
