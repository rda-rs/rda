//! End-to-end tests of `rda perms` and `rda invite`: they run the built
//! binary, without network access.

use std::path::Path;
use std::process::{Command, Output};

/// Runs the `rda` binary with `args` in `dir`.
fn rda_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rda"))
        .args(args)
        .current_dir(dir)
        .env_remove("RDA_APPLICATION_ID")
        .output()
        .expect("the rda binary runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn perms_round_trip() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let output = rda_in(dir, &["perms", "calc", "KICK_MEMBERS", "ban-members"]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    assert!(stdout.starts_with("6\n"), "{stdout}");

    let output = rda_in(dir, &["perms", "explain", "6"]);
    let stdout = text(&output.stdout);
    assert!(
        stdout.contains("Kick Members") && stdout.contains("Ban Members"),
        "{stdout}"
    );

    let output = rda_in(dir, &["perms", "calc", "fly"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).starts_with("error: unknown permission `fly`"));
}

#[test]
fn invite_from_a_saved_manifest() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("invite");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        r#"{"format": 1, "bot_permissions": "8192", "commands": [
            {"type": 1, "name": "purge", "description": "Clear messages",
             "default_member_permissions": "4"}]}"#,
    )
    .unwrap();
    std::fs::write(dir.join("commands.lock"), "[]\n").unwrap();

    let output = rda_in(
        &dir,
        &[
            "invite",
            "--from-commands",
            "--from",
            "manifest.json",
            "--client-id",
            "157730590492196864",
            "--permissions",
            "Send Messages",
        ],
    );
    assert!(output.status.success(), "{}", text(&output.stderr));
    let stdout = text(&output.stdout);
    // MANAGE_MESSAGES (8192) from the commands, SEND_MESSAGES (2048) asked
    // for; the command's default member permission (BAN_MEMBERS) is not
    // the bot's.
    assert!(
        stdout.starts_with(
            "https://discord.com/oauth2/authorize?client_id=157730590492196864&scope=bot&permissions=10240"
        ),
        "{stdout}"
    );
    assert!(!stdout.contains("BAN_MEMBERS"), "{stdout}");

    let output = rda_in(
        &dir,
        &[
            "invite",
            "--from-commands",
            "--from",
            "commands.lock",
            "--client-id",
            "1",
        ],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).contains("does not record bot permissions"));
}
