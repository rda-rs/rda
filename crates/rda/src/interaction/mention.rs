//! Command IDs for clickable command mentions (`</name:id>`).
//!
//! Discord shows a command mention as a link that fills in the command when
//! clicked, but it needs the command's ID, which Discord assigns when the
//! command is registered. The client records the IDs returned by its
//! command sync at start-up in a [`CommandIds`] registry; use it through
//! [`Ctx::mention_command`](super::ctx::Ctx::mention_command), or from a
//! [`Client`] with
//! [`Client::command_ids`].
//!
#![cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
#![cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
#![cfg_attr(
    feature = "gateway",
    doc = "[`Client::command_ids`]: crate::client::Client::command_ids"
)]
#![cfg_attr(
    not(feature = "gateway"),
    doc = "[`Client::command_ids`]: crate#feature-flags"
)]

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use rda_http::commands::RegisteredCommand;
use rda_model::command::{CommandKind, CommandSpec};
use rda_model::format::command_mention;
use rda_model::id::CommandId;
use rda_model::interaction::ApplicationCommandType;

use crate::error::{Error, Result};

/// The IDs of the bot's registered commands, by kind and name. Cheap to
/// clone; clones share the registry.
///
/// It is empty until the client has synced its commands, and holds the
/// commands of the sync target: the development guild's commands in a
/// debug build with a dev guild, the global commands otherwise. A mention
/// of a dev guild command works only in that guild. The commands that belong
/// to exactly one server are in it too, and work in that server.
///
/// An HTTP bot syncs nothing. Give it the IDs of the commands that
/// `rda commands sync` registered, see
/// [`from_commands`](Self::from_commands).
#[derive(Clone, Default)]
pub struct CommandIds(Arc<RwLock<Registry>>);

type Key = (ApplicationCommandType, String);
type Ids = HashMap<Key, CommandId>;

#[derive(Default)]
struct Registry {
    /// Those of the last sync.
    synced: Ids,
    /// Those of the commands that belong to one server.
    of_guilds: Ids,
}

fn by_name(commands: &[RegisteredCommand]) -> impl Iterator<Item = (Key, CommandId)> {
    commands
        .iter()
        .map(|command| ((command.kind, command.name.clone()), command.id))
}

impl CommandIds {
    /// The IDs of `commands`, for a bot that does not sync them itself.
    /// Pass the result to `HttpBotBuilder::state`, and
    /// [`Ctx::mention_command`](super::ctx::Ctx::mention_command) works in an
    /// HTTP bot too. A client keeps a registry of its own and ignores one
    /// given as a state.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::http::client::Http;
    /// use rda::http::commands::RegisteredCommand;
    /// use rda::interaction::mention::CommandIds;
    /// use rda::model::id::ApplicationId;
    ///
    /// # async fn ids(http: Http, application: ApplicationId) -> rda::Result<CommandIds> {
    /// let registered = http.api().list_application_commands(application).await?;
    /// let ids = CommandIds::from_commands(
    ///     registered
    ///         .into_iter()
    ///         .map(|command| RegisteredCommand::new(command.id, command.name, command.kind)),
    /// );
    /// # Ok(ids) }
    /// ```
    pub fn from_commands(commands: impl IntoIterator<Item = RegisteredCommand>) -> Self {
        let ids = Self::default();
        ids.replace(&commands.into_iter().collect::<Vec<_>>());
        ids
    }

    /// Replaces the registry with `commands`, the result of a sync.
    pub(crate) fn replace(&self, commands: &[RegisteredCommand]) {
        let ids = by_name(commands).collect();
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .synced = ids;
    }

    /// Adds `commands`, which belong to one server.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn add_of_guild(&self, commands: &[RegisteredCommand]) {
        let mut registry = self.0.write().unwrap_or_else(PoisonError::into_inner);
        registry.of_guilds.extend(by_name(commands));
    }

    /// The ID of the command of `kind` named `name`, if it is registered.
    pub fn get(&self, kind: CommandKind, name: &str) -> Option<CommandId> {
        let registry = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let key = (kind.into(), name.to_owned());
        let id = registry.synced.get(&key);
        id.or_else(|| registry.of_guilds.get(&key)).copied()
    }

    /// A clickable mention of the slash command defined by `spec`, with an
    /// optional subcommand `path` (`"add"` or `"group add"`): `</tag add:id>`.
    ///
    /// # Errors
    ///
    /// An internal error when `spec` is not a slash command (only slash
    /// commands can be mentioned) or is not registered, for example
    /// because the client has not synced its commands yet.
    pub fn mention(&self, spec: &CommandSpec, path: Option<&str>) -> Result<String> {
        let name = spec.name();
        if spec.kind() != CommandKind::Slash {
            return Err(Error::internal(format!(
                "`{name}` is not a slash command; only slash commands can be mentioned"
            )));
        }
        let id = self.get(CommandKind::Slash, name).ok_or_else(|| {
            Error::internal(format!(
                "the command `{name}` has no ID yet: it is mentioned before the client synced \
                 its commands, or it is not registered with the client"
            ))
        })?;
        let full = match path.map(str::trim).filter(|path| !path.is_empty()) {
            Some(path) => format!("{name} {path}"),
            None => name.to_owned(),
        };
        Ok(command_mention(&full, id))
    }
}

impl fmt::Debug for CommandIds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let registry = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let count = registry.synced.len() + registry.of_guilds.len();
        f.debug_struct("CommandIds")
            .field("commands", &count)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registered(id: u64, name: &str, kind: CommandKind) -> RegisteredCommand {
        RegisteredCommand::new(CommandId::new(id).unwrap(), name.to_owned(), kind)
    }

    #[test]
    fn mentions_use_the_synced_ids() {
        let ids = CommandIds::default();
        let tag = CommandSpec::slash("tag", "Manage tags");
        assert!(ids.mention(&tag, None).is_err(), "nothing synced yet");
        ids.replace(&[
            registered(10, "tag", CommandKind::Slash),
            registered(11, "Report user", CommandKind::User),
        ]);
        assert_eq!(ids.mention(&tag, None).unwrap(), "</tag:10>");
        assert_eq!(ids.mention(&tag, Some("add")).unwrap(), "</tag add:10>");
        assert_eq!(ids.mention(&tag, Some(" ")).unwrap(), "</tag:10>");
        let given = CommandIds::from_commands([registered(12, "tag", CommandKind::Slash)]);
        assert_eq!(given.mention(&tag, None).unwrap(), "</tag:12>");
        let menu = CommandSpec::user("Report user");
        assert_eq!(
            ids.get(CommandKind::User, "Report user").map(|id| id.get()),
            Some(11)
        );
        assert!(
            ids.mention(&menu, None).is_err(),
            "menus cannot be mentioned"
        );
    }
}
