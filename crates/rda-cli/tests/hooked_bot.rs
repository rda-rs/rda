//! End-to-end tests of the commands that run the bot's own binary, with a
//! stand-in for a bot: a program without dependencies, built by the tool.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A bot that, like a real one, reads its token first and answers the
/// tool's request then. It prints a line to standard output, as many
/// programs do.
const BOT: &str = r##"
use std::env::var;

fn main() {
    println!("starting up");
    if ["RDA_TOKEN", "RDA_TOKEN_FILE", "DISCORD_TOKEN"].iter().all(|name| var(name).is_err()) {
        eprintln!("no token");
        std::process::exit(78);
    }
    if let Ok(path) = var("RDA_EXPORT_COMMANDS") {
        let key = var("DISCORD_PUBLIC_KEY").unwrap_or_default();
        assert_eq!(key.len(), 64, "no public key");
        let manifest = r#"{"format": 1, "bot_permissions": "0", "commands": []}"#;
        std::fs::write(path, manifest).unwrap();
    }
    if let Ok(path) = var("RDA_JOBS_RESPONSE") {
        std::fs::write(path, r#"{"format": 1, "ok": true, "result": {"jobs": []}}"#).unwrap();
    }
}
"##;

/// A project in `name` under cargo's temporary directory for tests, with
/// [`BOT`] as its program.
fn project(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let manifest = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n"
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(dir.join("src/main.rs"), BOT).unwrap();
    dir
}

/// Runs `rda` with `args` in `dir`, with only the token `token` in the
/// environment, if any.
fn rda(dir: &Path, args: &[&str], token: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rda"));
    command
        .args(args)
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", dir.join("target"));
    for name in [
        "RDA_TOKEN",
        "RDA_TOKEN_FILE",
        "DISCORD_TOKEN",
        "DISCORD_PUBLIC_KEY",
    ] {
        command.env_remove(name);
    }
    if let Some(token) = token {
        command.env("DISCORD_TOKEN", token);
    }
    command.output().expect("the rda binary runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn the_commands_are_read_without_a_token() {
    let dir = project("hooked-check");
    let output = rda(&dir, &["commands", "check", "--update"], None);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let output = rda(&dir, &["commands", "check"], None);
    assert!(output.status.success(), "{}", text(&output.stderr));

    // A binary that is built already, by a program that no longer builds.
    let built = format!("target/debug/hooked-check{}", std::env::consts::EXE_SUFFIX);
    std::fs::write(dir.join("src/main.rs"), "not Rust").unwrap();
    let from_binary = ["commands", "check", "--exec", &built];
    let output = rda(&dir, &from_binary, None);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let output = rda(&dir, &["commands", "check"], None);
    assert_eq!(output.status.code(), Some(1), "the build fails");

    let old = r#"[{"type": 1, "name": "ping", "description": "Pong"}]"#;
    std::fs::write(dir.join("commands.lock"), old).unwrap();
    let output = rda(&dir, &from_binary, None);
    assert_eq!(output.status.code(), Some(3), "{}", text(&output.stderr));
}

#[test]
fn what_the_bot_prints_stays_out_of_the_json() {
    let dir = project("hooked-json");
    let output = rda(&dir, &["jobs", "list", "--json"], Some("abc.def"));
    assert!(output.status.success(), "{}", text(&output.stderr));
    let printed = text(&output.stdout);
    serde_json::from_str::<serde_json::Value>(&printed)
        .unwrap_or_else(|error| panic!("{error}: {printed}"));
    assert!(text(&output.stderr).contains("starting up"));
}
