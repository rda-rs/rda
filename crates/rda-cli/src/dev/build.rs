//! Building the bot for `rda dev`: runs `cargo build` and finds the
//! executable it produced.
//!
//! Cargo is asked for JSON messages on standard output, with the
//! diagnostics still rendered for people on standard error
//! (`--message-format=json-render-diagnostics`): the developer sees the
//! usual compiler output, and the tool reads the path of the built
//! binary from the `compiler-artifact` messages instead of guessing the
//! target folder layout.

use std::ffi::{OsStr, OsString};
use std::io::{BufRead as _, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

/// What to build.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Target {
    /// `--package`: the package of a workspace.
    pub(crate) package: Option<String>,
    /// `--bin`: the binary, when the package has several.
    pub(crate) bin: Option<String>,
    /// `--release`: an optimized build.
    pub(crate) release: bool,
}

impl Target {
    /// The arguments of `cargo` for this target.
    pub(crate) fn cargo_args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec![
            "build".into(),
            "--message-format=json-render-diagnostics".into(),
        ];
        if let Some(package) = &self.package {
            args.extend(["--package".into(), package.into()]);
        }
        if let Some(bin) = &self.bin {
            args.extend(["--bin".into(), bin.into()]);
        }
        if self.release {
            args.push("--release".into());
        }
        args
    }
}

/// A binary that a build produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Executable {
    /// The binary target's name.
    pub(crate) name: String,
    /// The path of the built file.
    pub(crate) path: PathBuf,
}

/// The result of a build, read from cargo's messages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// Whether cargo reported success.
    pub(crate) success: bool,
    /// The binaries built (or found up to date).
    pub(crate) executables: Vec<Executable>,
}

/// Reads cargo's JSON message lines. Lines that are not JSON (a build
/// script's output passes through) are ignored.
pub(crate) fn parse_messages<'a>(lines: impl IntoIterator<Item = &'a str>) -> Outcome {
    let mut outcome = Outcome::default();
    for line in lines {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match message["reason"].as_str() {
            Some("compiler-artifact") => {
                let is_bin = message["target"]["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"));
                if let (true, Some(path), Some(name)) = (
                    is_bin,
                    message["executable"].as_str(),
                    message["target"]["name"].as_str(),
                ) {
                    outcome.executables.push(Executable {
                        name: name.to_owned(),
                        path: PathBuf::from(path),
                    });
                }
            }
            Some("build-finished") => {
                outcome.success = message["success"].as_bool().unwrap_or(false);
            }
            _ => {}
        }
    }
    outcome
}

/// Picks the binary to run from a successful build.
///
/// # Errors
///
/// A message when the build produced no binary, or several and `bin` does
/// not name one of them.
pub(crate) fn pick(outcome: &Outcome, bin: Option<&str>) -> Result<Executable, String> {
    if let Some(bin) = bin {
        return outcome
            .executables
            .iter()
            .find(|executable| executable.name == bin)
            .cloned()
            .ok_or_else(|| format!("the build produced no binary named `{bin}`"));
    }
    match outcome.executables.as_slice() {
        [] => Err(
            "the build produced no binary; is this a bot project with a \
                   src/main.rs (or pick a package with --package)? A Cloudflare \
                   Worker needs a small binary for its commands: see \
                   https://rda.rs/guide/workers.html"
                .to_owned(),
        ),
        [one] => Ok(one.clone()),
        several => {
            let names: Vec<_> = several.iter().map(|e| e.name.as_str()).collect();
            Err(format!(
                "the build produced several binaries ({}); pick one with --bin",
                names.join(", ")
            ))
        }
    }
}

/// The bot's binary: `exec` when given, else the one that a build of `target`
/// makes.
///
/// # Errors
///
/// A message when the build fails or its binary is not clear.
pub(crate) fn executable(exec: Option<&Path>, target: &Target) -> Result<PathBuf, String> {
    if let Some(path) = exec {
        return Ok(path.to_owned());
    }
    let outcome = run_cargo(&target.cargo_args())?;
    if !outcome.success {
        return Err("the build failed; fix the errors above and try again".to_owned());
    }
    Ok(pick(&outcome, target.bin.as_deref())?.path)
}

/// Runs `cargo` with `args` in the current folder. Cargo's progress and
/// diagnostics go to the terminal; its JSON messages are read.
///
/// # Errors
///
/// A message when cargo cannot be started.
pub(crate) fn run_cargo(args: &[OsString]) -> Result<Outcome, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut child = Command::new(&cargo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| not_started(&cargo, &error))?;
    let mut lines = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        lines.extend(BufReader::new(stdout).lines().map_while(Result::ok));
    }
    let status = child
        .wait()
        .map_err(|error| format!("cargo did not finish: {error}"))?;
    let mut outcome = parse_messages(lines.iter().map(String::as_str));
    outcome.success &= status.success();
    Ok(outcome)
}

/// Why `cargo` could not be started, and what to do: the tool may be there
/// without Rust, as a downloaded binary.
fn not_started(cargo: &OsStr, error: &std::io::Error) -> String {
    let cargo = cargo.to_string_lossy();
    if error.kind() == ErrorKind::NotFound {
        format!(
            "cannot find `{cargo}`, which builds the bot; install Rust from https://rustup.rs and \
             open a new terminal"
        )
    } else {
        format!("cannot run {cargo}: {error}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGES: &str = r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"helpers"},"executable":null}
{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"my-bot"},"executable":"/p/target/debug/my-bot","fresh":false}
warning: output of a build script
{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"admin"},"executable":"/p/target/debug/admin","fresh":true}
{"reason":"build-finished","success":true}"#;

    #[test]
    fn messages_give_the_binaries_and_the_result() {
        let outcome = parse_messages(MESSAGES.lines());
        assert!(outcome.success);
        let names: Vec<_> = outcome
            .executables
            .iter()
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(names, ["my-bot", "admin"]);
        assert_eq!(
            outcome.executables[0].path,
            PathBuf::from("/p/target/debug/my-bot")
        );
        let failed = parse_messages([r#"{"reason":"build-finished","success":false}"#]);
        assert_eq!(failed, Outcome::default());
    }

    #[test]
    fn a_machine_without_rust_is_told_to_install_it() {
        let missing = not_started("cargo".as_ref(), &ErrorKind::NotFound.into());
        assert!(missing.contains("install Rust from https://rustup.rs"));
        let refused = not_started("cargo".as_ref(), &ErrorKind::PermissionDenied.into());
        assert!(refused.starts_with("cannot run cargo: "), "{refused}");
    }

    #[test]
    fn picking_the_binary() {
        let outcome = parse_messages(MESSAGES.lines());
        assert_eq!(pick(&outcome, Some("admin")).unwrap().name, "admin");
        let several = pick(&outcome, None).unwrap_err();
        assert!(
            several.contains("(my-bot, admin); pick one with --bin"),
            "{several}"
        );
        assert!(
            pick(&outcome, Some("other"))
                .unwrap_err()
                .contains("`other`")
        );
        let one = parse_messages(MESSAGES.lines().take(2));
        assert_eq!(pick(&one, None).unwrap().name, "my-bot");
        assert!(
            pick(&Outcome::default(), None)
                .unwrap_err()
                .contains("no binary")
        );
    }

    #[test]
    fn cargo_arguments() {
        let target = Target {
            package: Some("bot".into()),
            bin: Some("main".into()),
            release: true,
        };
        assert_eq!(
            target.cargo_args(),
            [
                "build",
                "--message-format=json-render-diagnostics",
                "--package",
                "bot",
                "--bin",
                "main",
                "--release"
            ]
        );
        assert_eq!(Target::default().cargo_args().len(), 2);
    }
}
