//! Hooks for the `rda` command-line tool, which runs a bot's own binary:
//!
//! - [`EXPORT_COMMANDS_ENV`]: `rda commands` and `rda invite` read the
//!   bot's commands from the binary instead of guessing them from the
//!   source. With the variable set to a file path, [`Client::run`] and its
//!   variants write the [command manifest](Client::command_manifest) there
//!   and return at once, without connecting to Discord.
//! - [`STOP_ON_STDIN_EOF_ENV`]: `rda dev` restarts the bot after each
//!   build. A portable graceful stop (Windows has no `SIGTERM` to send to
//!   another process) is to close the bot's standard input: with the
//!   variable set, [`Client::run`] shuts down gracefully, as on Ctrl-C,
//!   when its standard input ends, so the next start can resume the
//!   saved sessions.
//!
//! - `RDA_JOBS_REQUEST` and `RDA_JOBS_RESPONSE`: `rda jobs` manages the
//!   bot's jobs through the bot's own store; see `jobs_tool`.
//! - `RDA_RESHARD_REQUEST` and `RDA_RESHARD_RESPONSE`: `rda reshard` shows
//!   or requests a shard generation in the bot's store; see
//!   `reshard_tool`.
//! - `RDA_FATAL_REQUEST` and `RDA_FATAL_RESPONSE`: `rda fatal` shows or
//!   deletes the crash-loop marker in the bot's store; see `fatal_tool`.
//!
//! They are read only when set; a bot run normally never sees them.

use std::io::Read as _;
use std::path::Path;

use rda_model::command::CommandSpec;
use rda_model::command_lock;
use rda_model::permissions::Permissions;

use super::Client;
use crate::error::{Error, Result};

/// The environment variable naming the file [`Client::run`] writes the
/// command manifest to, instead of running.
pub(crate) const EXPORT_COMMANDS_ENV: &str = "RDA_EXPORT_COMMANDS";

/// The environment variable that makes [`Client::run`] also stop when its
/// standard input ends.
pub(crate) const STOP_ON_STDIN_EOF_ENV: &str = "RDA_STOP_ON_STDIN_EOF";

/// The version of the manifest format, raised on incompatible changes.
const MANIFEST_FORMAT: u32 = 1;

/// The command manifest of `commands`; see [`Client::command_manifest`].
pub(crate) fn manifest(commands: &[CommandSpec], bot_permissions: Permissions) -> String {
    // The lock rendering is the normalized, stably ordered command list;
    // the manifest wraps it with what the tool needs besides.
    format!(
        "{{\n\"format\": {MANIFEST_FORMAT},\n\"bot_permissions\": \"{}\",\n\"commands\": {}}}\n",
        bot_permissions.bits(),
        command_lock::render(commands).trim_end()
    )
}

/// Writes `client`'s manifest to `path` if [`EXPORT_COMMANDS_ENV`] is
/// set. Returns `None` when it is not, so the caller runs as usual.
pub(crate) fn export_if_requested(client: &Client) -> Option<Result> {
    let path = std::env::var_os(EXPORT_COMMANDS_ENV)?;
    Some(write_manifest(Path::new(&path), &client.command_manifest()))
}

/// Writes `manifest` to `path`.
fn write_manifest(path: &Path, manifest: &str) -> Result {
    std::fs::write(path, manifest).map_err(|error| {
        Error::internal(format!(
            "cannot write the command manifest to {} ({EXPORT_COMMANDS_ENV}): {error}",
            path.display()
        ))
    })?;
    tracing::info!(path = %path.display(), "wrote the command manifest; not connecting");
    Ok(())
}

/// Completes when standard input ends (or fails), if
/// [`STOP_ON_STDIN_EOF_ENV`] is set; never completes otherwise.
pub(crate) async fn stdin_closed() {
    if std::env::var_os(STOP_ON_STDIN_EOF_ENV).is_none() {
        return std::future::pending().await;
    }
    let (closed, wait) = tokio::sync::oneshot::channel::<()>();
    // A blocking read on its own thread: tokio's stdin would hold up the
    // runtime's shutdown while the read blocks. The thread is detached and
    // ends with the process.
    let spawned = std::thread::Builder::new()
        .name("rda-stdin-watch".to_owned())
        .spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buffer = [0; 256];
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
            let _ = closed.send(());
        });
    if spawned.is_err() || wait.await.is_err() {
        std::future::pending::<()>().await;
    }
    tracing::info!("standard input closed ({STOP_ON_STDIN_EOF_ENV}); shutting down");
}

#[cfg(test)]
mod tests {
    use rda_model::command::{CommandOption, CommandSpec, OptionKind};
    use serde_json::Value;

    use super::*;

    #[test]
    fn the_manifest_holds_the_normalized_commands_and_permissions() {
        let commands = [
            CommandSpec::slash("roll", "Roll a die").option(CommandOption::new(
                OptionKind::Integer,
                "sides",
                "Number of sides",
            )),
            CommandSpec::slash("ban", "Ban a member")
                .default_member_permissions(Permissions::BAN_MEMBERS),
        ];
        let text = manifest(
            &commands,
            Permissions::BAN_MEMBERS | Permissions::SEND_MESSAGES,
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["format"], 1);
        assert_eq!(
            value["bot_permissions"],
            (Permissions::BAN_MEMBERS | Permissions::SEND_MESSAGES)
                .bits()
                .to_string()
        );
        let listed = value["commands"].as_array().unwrap();
        let expected: Value = serde_json::from_str(&command_lock::render(&commands)).unwrap();
        assert_eq!(listed, expected.as_array().unwrap());
        assert_eq!(listed[0]["name"], "ban");
        assert_eq!(listed[0]["default_member_permissions"], "4");

        let empty: Value = serde_json::from_str(&manifest(&[], Permissions::empty())).unwrap();
        assert_eq!(empty["commands"], Value::Array(Vec::new()));
        assert_eq!(empty["bot_permissions"], "0");
    }

    #[test]
    fn a_manifest_that_cannot_be_written_is_an_error() {
        let error = write_manifest(Path::new("missing-folder/x/manifest.json"), "{}").unwrap_err();
        assert!(error.to_string().contains(EXPORT_COMMANDS_ENV), "{error}");
    }
}
