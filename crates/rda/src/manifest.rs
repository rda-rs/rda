//! The command manifest: a bot's commands as a file for the `rda`
//! command-line tool, written by the bot itself.

use std::ffi::OsStr;
use std::path::Path;

use rda_model::command::CommandSpec;
use rda_model::command_lock;
use rda_model::permissions::Permissions;

use crate::error::{Error, Result};

/// The environment variable naming the file a bot writes its command
/// manifest to, instead of running.
pub(crate) const EXPORT_COMMANDS_ENV: &str = "RDA_EXPORT_COMMANDS";

/// The version of the manifest format, raised on incompatible changes.
const MANIFEST_FORMAT: u32 = 1;

/// The command manifest of `commands`; see `Client::command_manifest`.
pub(crate) fn manifest(commands: &[CommandSpec], bot_permissions: Permissions) -> String {
    // The lock rendering is the normalized, stably ordered command list;
    // the manifest wraps it with what the tool needs besides.
    format!(
        "{{\n\"format\": {MANIFEST_FORMAT},\n\"bot_permissions\": \"{}\",\n\"commands\": {}}}\n",
        bot_permissions.bits(),
        command_lock::render(commands).trim_end()
    )
}

/// Writes the manifest to the file the environment asks for. Returns
/// `None` when it asks for none, so the caller runs as usual.
pub(crate) fn export_if_requested(manifest: impl FnOnce() -> String) -> Option<Result> {
    let path = std::env::var_os(EXPORT_COMMANDS_ENV)?;
    Some(write_manifest(&path, &manifest()))
}

/// Writes `manifest` to `path`.
fn write_manifest(path: &OsStr, manifest: &str) -> Result {
    let path = Path::new(path);
    std::fs::write(path, manifest).map_err(|error| {
        Error::internal(format!(
            "cannot write the command manifest to {} ({EXPORT_COMMANDS_ENV}): {error}",
            path.display()
        ))
    })?;
    tracing::info!(path = %path.display(), "wrote the command manifest; not connecting");
    Ok(())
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
        let error = write_manifest(OsStr::new("missing-folder/x/manifest.json"), "{}").unwrap_err();
        assert!(error.to_string().contains(EXPORT_COMMANDS_ENV), "{error}");
    }
}
