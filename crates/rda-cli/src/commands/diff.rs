//! Comparing the bot's commands with the registered ones, and syncing
//! them.
//!
//! The comparison here is for people: it names each command and the
//! fields that differ. The sync itself, with its guards against removing
//! many commands, is the library's engine
//! ([`Http::sync_normalized_commands`]), the same one the bot runs at
//! start-up, so the preview and the bot never disagree.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use rda_http::client::{Http, RawResponse};
use rda_http::commands::CommandSync;
use rda_http::request::Request;
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_model::command::NormalizedCommand;
use rda_model::id::{ApplicationId, GuildId};
use rda_model::interaction::ApplicationCommandType;
use serde_json::Value;

// discord: developers/interactions/application-commands.mdx, "Application
// Command Types" (PRIMARY_ENTRY_POINT can only be global).
const ENTRY_POINT: ApplicationCommandType = ApplicationCommandType::PrimaryEntryPoint;

/// How one command differs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// Defined locally, not registered.
    Create,
    /// Registered with a different definition: the top-level fields that
    /// differ.
    Update(Vec<String>),
    /// Registered, not defined locally.
    Delete,
    /// An entry point registered but not defined locally: kept, because
    /// Discord refuses an overwrite without it.
    KeepEntryPoint,
}

/// The differences between local and registered commands, ordered by
/// command type and name. Unchanged commands are left out.
pub(crate) fn compare(
    local: &[NormalizedCommand],
    remote: &[NormalizedCommand],
) -> Vec<(String, Change)> {
    let key = |command: &NormalizedCommand| (command.kind(), command.name().to_owned());
    let mut changes = Vec::new();
    for command in local {
        match remote.iter().find(|other| key(other) == key(command)) {
            None => changes.push((key(command), Change::Create)),
            Some(registered) => {
                // As the sync engine compares: what the definition leaves
                // to Discord's default is whatever is registered.
                let command = command.with_registered_defaults(registered);
                if *registered != command {
                    changes.push((
                        key(&command),
                        Change::Update(changed_fields(command.as_value(), registered.as_value())),
                    ));
                }
            }
        }
    }
    for command in remote {
        if !local.iter().any(|other| key(other) == key(command)) {
            let change = if command.kind() == ENTRY_POINT {
                Change::KeepEntryPoint
            } else {
                Change::Delete
            };
            changes.push((key(command), change));
        }
    }
    changes.sort_by_cached_key(|((kind, name), _)| (kind.value(), name.clone()));
    changes
        .into_iter()
        .map(|((kind, name), change)| (display_name(kind, &name), change))
        .collect()
}

/// The top-level keys whose values differ between two command objects.
fn changed_fields(local: &Value, remote: &Value) -> Vec<String> {
    let keys = |value: &Value| -> BTreeSet<String> {
        value
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default()
    };
    keys(local)
        .union(&keys(remote))
        .filter(|key| local.get(key.as_str()) != remote.get(key.as_str()))
        .cloned()
        .collect()
}

/// How a command is named in the output: `/name` for slash commands.
pub(crate) fn display_name(kind: ApplicationCommandType, name: &str) -> String {
    match kind {
        ApplicationCommandType::Chat => format!("/{name}"),
        ApplicationCommandType::User => format!("{name} (user menu)"),
        ApplicationCommandType::Message => format!("{name} (message menu)"),
        ApplicationCommandType::PrimaryEntryPoint => format!("{name} (entry point)"),
        _ => format!("{name} (type {})", kind.value()),
    }
}

/// Renders the differences, one line per command, and a summary.
pub(crate) fn render(place: &str, changes: &[(String, Change)]) -> String {
    let mut out = String::new();
    let counted = changes
        .iter()
        .filter(|(_, change)| *change != Change::KeepEntryPoint)
        .count();
    if counted == 0 {
        let _ = writeln!(out, "The commands {place} are up to date.");
        return out;
    }
    let _ = writeln!(out, "Commands {place}:");
    for (name, change) in changes {
        let _ = match change {
            Change::Create => writeln!(out, "  + {name}  (new)"),
            Change::Update(fields) => writeln!(out, "  ~ {name}  ({})", fields.join(", ")),
            Change::Delete => writeln!(out, "  - {name}  (removed)"),
            Change::KeepEntryPoint => {
                writeln!(
                    out,
                    "  = {name}  (kept: an entry point is only defined on Discord)"
                )
            }
        };
    }
    let _ = writeln!(
        out,
        "{counted} {} to sync.",
        if counted == 1 { "change" } else { "changes" }
    );
    out
}

/// Where to sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// The global commands.
    Global,
    /// One guild's commands.
    Guild(GuildId),
}

impl Place {
    /// Describes the place for the output.
    pub(crate) fn describe(self) -> String {
        match self {
            Self::Global => "registered globally".to_owned(),
            Self::Guild(guild) => format!("in guild {guild}"),
        }
    }

    /// Keeps the commands this place can take, in the form it compares
    /// them in: a guild cannot have an entry point command, and its
    /// commands have no `contexts` or `integration_types`.
    pub(crate) fn filter(self, commands: &[NormalizedCommand]) -> Vec<NormalizedCommand> {
        commands
            .iter()
            .filter(|command| self == Self::Global || command.kind() != ENTRY_POINT)
            .map(|command| self.scoped(command))
            .collect()
    }

    /// `command` as this place compares it: without `contexts` and
    /// `integration_types` in a guild, which uses neither.
    pub(crate) fn scoped(self, command: &NormalizedCommand) -> NormalizedCommand {
        match self {
            Self::Global => command.clone(),
            Self::Guild(_) => command.guild_scoped(),
        }
    }

    /// The sync settings for this place.
    pub(crate) fn sync(self) -> CommandSync {
        match self {
            Self::Global => CommandSync::global(),
            Self::Guild(guild) => CommandSync::guild(guild),
        }
    }
}

/// Fetches the commands registered at `place`, normalized.
///
/// # Errors
///
/// A message when the request fails or the answer is not a command list.
pub(crate) async fn registered(
    http: &Http,
    application: ApplicationId,
    place: Place,
) -> Result<Vec<NormalizedCommand>, String> {
    let route = match place {
        Place::Global => {
            let path = format!("/applications/{application}/commands");
            Route::new(
                Method::Get,
                "/applications/{application_id}/commands",
                Major::None,
                RouteKind::Standard,
                path,
            )
        }
        Place::Guild(guild) => {
            let path = format!("/applications/{application}/guilds/{guild}/commands");
            Route::new(
                Method::Get,
                "/applications/{application_id}/guilds/{guild_id}/commands",
                Major::Guild(guild.get()),
                RouteKind::Standard,
                path,
            )
        }
    };
    let response = Request::<RawResponse>::new(http, route)
        .query("with_localizations", true)
        .await
        .map_err(|error| format!("cannot read the registered commands: {error}"))?;
    match serde_json::from_slice::<Value>(response.bytes()) {
        Ok(Value::Array(items)) => Ok(items
            .into_iter()
            .map(|item| place.scoped(&NormalizedCommand::from_value(item)))
            .collect()),
        _ => Err("Discord returned an unreadable command list".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn command(value: Value) -> NormalizedCommand {
        NormalizedCommand::from_value(value)
    }

    #[test]
    fn changes_name_commands_and_fields() {
        let local = [
            command(json!({"type": 1, "name": "ping", "description": "Pong!"})),
            command(json!({"type": 1, "name": "ban", "description": "Ban",
                           "default_member_permissions": "4"})),
            command(json!({"type": 2, "name": "Report"})),
            command(json!({"type": 1, "name": "roll", "description": "Roll"})),
        ];
        let remote = [
            command(json!({"id": "1", "type": 1, "name": "ping", "description": "Pong"})),
            command(
                json!({"id": "2", "type": 1, "name": "ban", "description": "Ban",
                           "nsfw": false}),
            ),
            command(json!({"id": "3", "type": 1, "name": "old", "description": "Old"})),
            command(
                json!({"id": "4", "type": 4, "name": "launch", "description": "Go",
                           "handler": 2}),
            ),
            command(json!({"id": "5", "type": 1, "name": "roll", "description": "Roll"})),
        ];
        assert_eq!(
            compare(&local, &remote),
            [
                (
                    "/ban".to_owned(),
                    Change::Update(vec!["default_member_permissions".into()])
                ),
                ("/old".to_owned(), Change::Delete),
                (
                    "/ping".to_owned(),
                    Change::Update(vec!["description".into()])
                ),
                ("Report (user menu)".to_owned(), Change::Create),
                ("launch (entry point)".to_owned(), Change::KeepEntryPoint),
            ]
        );
        assert!(compare(&local[3..], &remote[4..]).is_empty());
    }

    #[test]
    fn rendering() {
        let changes = [
            (
                "/ban".to_owned(),
                Change::Update(vec!["description".into(), "options".into()]),
            ),
            ("/old".to_owned(), Change::Delete),
            ("/ping".to_owned(), Change::Create),
            ("launch (entry point)".to_owned(), Change::KeepEntryPoint),
        ];
        assert_eq!(
            render("in guild 5", &changes),
            "Commands in guild 5:\n  ~ /ban  (description, options)\n  - /old  (removed)\n  \
             + /ping  (new)\n  = launch (entry point)  (kept: an entry point is only defined \
             on Discord)\n3 changes to sync.\n"
        );
        assert_eq!(
            render("registered globally", &changes[3..]),
            "The commands registered globally are up to date.\n"
        );
    }

    #[test]
    fn guilds_take_no_entry_points() {
        let commands = [
            command(json!({"type": 1, "name": "ping", "description": "Pong"})),
            command(json!({"type": 4, "name": "launch", "description": "Go", "handler": 2})),
        ];
        let guild = Place::Guild(GuildId::new(5).unwrap());
        assert_eq!(guild.filter(&commands).len(), 1);
        assert_eq!(Place::Global.filter(&commands).len(), 2);
        assert_eq!(guild.describe(), "in guild 5");
        assert_eq!(guild.sync(), CommandSync::guild(GuildId::new(5).unwrap()));
    }
}
