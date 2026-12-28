//! The command sync engine: registers a bot's application commands with as
//! few requests as possible.
//!
//! [`Http::sync_commands`] fetches the commands registered now, compares
//! them with the local [`CommandSpec`]s in normalized form, and does
//! nothing when they match. Otherwise it sends one bulk overwrite, which
//! keeps the IDs of commands that stay (only new commands count against
//! Discord's daily creation limit). Two guards protect against a
//! misconfigured deployment wiping a bot's commands: an empty local list is
//! never synced over registered commands, and removing more than 20% of
//! them (and more than three) needs [`CommandSync::allow_mass_delete`].
//! [`CommandSync::force`] skips both guards and always sends the overwrite,
//! for when the local list is meant to replace whatever is registered.
//! [`CommandSync::dry_run`] reports what a sync would change, guards
//! included, without changing anything.
//! An Activity's entry-point command that exists remotely but not locally
//! is carried over unchanged, because Discord rejects an overwrite without
//! it.
//!
//! Two fields compare by where the command is registered: a guild sync
//! leaves out `contexts` and `integration_types` on both sides (Discord
//! uses them only for global commands, see
//! [`NormalizedCommand::guild_scoped`]), and a local definition without
//! `integration_types` takes the registered command's value (Discord
//! fills in the application's default, see
//! [`NormalizedCommand::with_registered_defaults`]); set the field to
//! change it.

use std::collections::{HashMap, HashSet};
use std::fmt;

use rda_model::command::{CommandError, CommandKind, CommandSpec, NormalizedCommand};
use rda_model::id::{ApplicationId, CommandId, GuildId};
use rda_model::interaction::ApplicationCommandType;
use rda_model::json::JsonError;
use serde_json::Value;

use crate::client::{Http, RawResponse};
use crate::error::HttpError;
use crate::request::{Request, join};
use crate::route::{Major, Method, Route, RouteKind};

// discord: developers/interactions/application-commands.mdx, "Application
// Command Types".
const ENTRY_POINT: ApplicationCommandType = ApplicationCommandType::PrimaryEntryPoint;

/// Where and how to sync commands.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct CommandSync {
    guild: Option<GuildId>,
    allow_mass_delete: bool,
    force: bool,
    dry_run: bool,
}

impl CommandSync {
    /// Syncs the global commands (available everywhere; changes can take a
    /// moment to show in clients).
    pub fn global() -> Self {
        Self {
            guild: None,
            allow_mass_delete: false,
            force: false,
            dry_run: false,
        }
    }

    /// Syncs the commands of one guild (visible at once; use it for a
    /// development server).
    pub fn guild(guild: GuildId) -> Self {
        Self {
            guild: Some(guild),
            allow_mass_delete: false,
            force: false,
            dry_run: false,
        }
    }

    /// Allows a sync that removes more than 20% (and more than three) of
    /// the registered commands.
    pub fn allow_mass_delete(self) -> Self {
        self.allow_mass_delete_if(true)
    }

    /// Allows a mass delete like [`allow_mass_delete`](Self::allow_mass_delete)
    /// if `condition` is true and keeps the guard if it is false. Use it
    /// when the choice comes from outside the code, such as a flag of a
    /// deployment script.
    pub fn allow_mass_delete_if(mut self, condition: bool) -> Self {
        self.allow_mass_delete = condition;
        self
    }

    /// Makes the sync a forced bulk overwrite: the bulk overwrite is sent
    /// even when the registered commands already match, and neither guard
    /// applies, so an empty local list removes every registered command
    /// and any number of commands may be removed.
    ///
    /// Use it when the local list is the whole truth, for example a tool
    /// that resets a test guild, or a deployment that removes every
    /// command on purpose. The sync still fetches the registered commands
    /// first, so commands that stay keep their IDs (and do not count
    /// against Discord's daily creation limit), and an Activity's entry
    /// point command that exists only remotely is still carried over,
    /// because Discord rejects an overwrite without it.
    ///
    /// ```
    /// use rda_http::commands::CommandSync;
    /// use rda_model::id::GuildId;
    ///
    /// let guild = GuildId::new(81384788765712384).unwrap();
    /// // Replaces the guild's commands with the given list, whatever it holds.
    /// let sync = CommandSync::guild(guild).force();
    /// # let _ = sync;
    /// ```
    pub fn force(self) -> Self {
        self.force_if(true)
    }

    /// Overwrites like [`force`](Self::force) if `condition` is true and
    /// compares first if it is false. Use it when the choice comes from
    /// outside the code, such as a `--force` flag of a deployment script.
    pub fn force_if(mut self, condition: bool) -> Self {
        self.force = condition;
        self
    }

    /// Makes the sync a dry run: the registered commands are fetched and
    /// compared, and the [`SyncReport`] lists what would be created,
    /// updated and deleted, but the bulk overwrite is never sent. The
    /// guards still apply, so a sync that would be refused fails the same
    /// way. The report's [`changed`](SyncReport::changed) is always
    /// `false` and its [`commands`](SyncReport::commands) are the ones
    /// registered now.
    ///
    /// Use it to preview a sync, for example in a deployment pipeline
    /// before the real one.
    pub fn dry_run(self) -> Self {
        self.dry_run_if(true)
    }

    /// Only reports, like [`dry_run`](Self::dry_run), if `condition` is
    /// true and syncs for real if it is false. Use it when the choice
    /// comes from outside the code, such as a `--dry-run` flag of a
    /// deployment script.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::commands::CommandSync;
    ///
    /// let preview = std::env::args().any(|arg| arg == "--dry-run");
    /// let sync = CommandSync::global().dry_run_if(preview);
    /// # let _ = sync;
    /// ```
    pub fn dry_run_if(mut self, condition: bool) -> Self {
        self.dry_run = condition;
        self
    }
}

/// A command as registered with Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RegisteredCommand {
    /// Its ID, for mentions such as `</name:id>`.
    pub id: CommandId,
    /// Its name.
    pub name: String,
    /// Its type.
    pub kind: ApplicationCommandType,
}

impl RegisteredCommand {
    /// Command `id` named `name` of type `kind`, which can also be a
    /// [`CommandKind`].
    pub fn new(
        id: CommandId,
        name: impl Into<String>,
        kind: impl Into<ApplicationCommandType>,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            kind: kind.into(),
        }
    }
}

/// What a sync did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SyncReport {
    /// Whether the bulk overwrite was sent: `false` when the commands
    /// already matched and the sync was not [forced](CommandSync::force),
    /// and for a [dry run](CommandSync::dry_run).
    pub changed: bool,
    /// Names of commands that were new.
    pub created: Vec<String>,
    /// Names of commands whose definition changed.
    pub updated: Vec<String>,
    /// Names of commands that were removed.
    pub deleted: Vec<String>,
    /// The registered commands after the sync.
    pub commands: Vec<RegisteredCommand>,
}

/// Why a sync did not happen.
#[derive(Debug)]
#[non_exhaustive]
pub enum SyncError {
    /// A local command breaks Discord's limits.
    Invalid(CommandError),
    /// Two local commands of the same type share a name.
    #[non_exhaustive]
    Duplicate {
        /// The name.
        name: String,
    },
    /// The local list is empty but commands are registered; nothing was
    /// changed. To remove them on purpose, use [`Http::clear_commands`] or
    /// a [forced](CommandSync::force) sync.
    #[non_exhaustive]
    EmptyLocal {
        /// How many commands are registered.
        registered: usize,
    },
    /// The sync would remove many commands; nothing was changed. Use
    /// [`CommandSync::allow_mass_delete`] if this is intended.
    #[non_exhaustive]
    MassDelete {
        /// How many commands are registered.
        registered: usize,
        /// How many would be removed.
        removing: usize,
    },
    /// A server's own command has the type and name of one of the bot's
    /// commands; nothing was changed. See [`GuildCommands::refusing`].
    #[non_exhaustive]
    Reserved {
        /// The name.
        name: String,
    },
    /// A request failed.
    Http(HttpError),
    /// Discord returned a command list that could not be read.
    Malformed,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(error) => write!(f, "{error}"),
            Self::Duplicate { name } => write!(
                f,
                "two commands of the same type are named `{name}`; rename or remove one"
            ),
            Self::EmptyLocal { registered } => write!(
                f,
                "refusing to remove all {registered} registered commands: the local list is \
                 empty; add the bot's commands to it, or remove them on purpose with \
                 `Http::clear_commands`"
            ),
            Self::MassDelete {
                registered,
                removing,
            } => write!(
                f,
                "refusing to remove {removing} of {registered} registered commands; \
                 allow it with CommandSync::allow_mass_delete"
            ),
            Self::Reserved { name } => {
                write!(f, "`{name}` is a command of the bot; choose another name")
            }
            Self::Http(error) => write!(f, "command sync request failed: {error}"),
            Self::Malformed => f.write_str("Discord returned an unreadable command list"),
        }
    }
}

impl std::error::Error for SyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(error) => Some(error),
            Self::Http(error) => Some(error),
            _ => None,
        }
    }
}

impl From<HttpError> for SyncError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

/// A command Discord returned: its ID and normalized form.
struct Remote {
    id: CommandId,
    command: NormalizedCommand,
}

impl Remote {
    fn read(item: Value) -> Result<Self, SyncError> {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| id.parse::<u64>().ok())
            .and_then(CommandId::new)
            .ok_or(SyncError::Malformed)?;
        Ok(Self {
            id,
            command: NormalizedCommand::from_value(item),
        })
    }
}

impl Http {
    /// Makes the registered commands of `application` (globally or in one
    /// guild) match `commands`, with at most two requests: a fetch, and a
    /// bulk overwrite only if something differs (or always, when `sync` is
    /// [forced](CommandSync::force)). See the [module docs](crate::commands)
    /// for the guards.
    ///
    /// # Errors
    ///
    /// [`SyncError`]: an invalid or duplicate local command, a refused
    /// removal, or a failed request.
    pub async fn sync_commands(
        &self,
        application: ApplicationId,
        sync: &CommandSync,
        commands: &[CommandSpec],
    ) -> Result<SyncReport, SyncError> {
        let mut local = Vec::with_capacity(commands.len());
        for spec in commands {
            spec.validate().map_err(SyncError::Invalid)?;
            local.push(spec.normalized());
        }
        self.sync_normalized_commands(application, sync, &local)
            .await
    }

    /// [`sync_commands`](Self::sync_commands) for commands that are
    /// already in normalized form, such as the commands of a
    /// `commands.lock` file or a bot's exported command manifest, read
    /// with [`NormalizedCommand::from_value`].
    ///
    /// The commands are not checked against Discord's limits here (a
    /// [`CommandSpec`] is checked when it is normalized); Discord rejects
    /// an invalid one with an error.
    ///
    /// # Errors
    ///
    /// [`SyncError`]: a duplicate local command, a refused removal, or a
    /// failed request.
    pub async fn sync_normalized_commands(
        &self,
        application: ApplicationId,
        sync: &CommandSync,
        local: &[NormalizedCommand],
    ) -> Result<SyncReport, SyncError> {
        let mut seen = HashSet::new();
        for command in local {
            if !seen.insert((command.kind(), command.name().to_owned())) {
                return Err(SyncError::Duplicate {
                    name: command.name().to_owned(),
                });
            }
        }

        let list =
            Request::<RawResponse>::new(self, self.commands_route(application, sync, Method::Get))
                .query("with_localizations", true)
                .await?;
        let mut remote = parse(list.bytes())?;
        // Guild commands ignore `contexts` and `integration_types`, so
        // neither side's values for them count.
        let guild_scoped: Vec<NormalizedCommand>;
        let local = if sync.guild.is_some() {
            for existing in &mut remote {
                existing.command = existing.command.guild_scoped();
            }
            guild_scoped = local.iter().map(NormalizedCommand::guild_scoped).collect();
            guild_scoped.as_slice()
        } else {
            local
        };
        let by_key: HashMap<_, _> = remote
            .iter()
            .map(|remote| ((remote.command.kind(), remote.command.name()), remote))
            .collect();

        let mut report = SyncReport::default();
        let mut body = Vec::with_capacity(local.len() + 1);
        for command in local {
            let mut value = command.as_value().clone();
            match by_key.get(&(command.kind(), command.name())) {
                Some(existing) => {
                    // What the definition leaves to Discord's default is
                    // whatever is registered now.
                    let command = command.with_registered_defaults(&existing.command);
                    value = command.as_value().clone();
                    if existing.command != command {
                        report.updated.push(command.name().to_owned());
                    }
                    if let Value::Object(object) = &mut value {
                        object.insert("id".into(), existing.id.get().to_string().into());
                    }
                }
                None => report.created.push(command.name().to_owned()),
            }
            body.push(value);
        }
        let mut registered = 0;
        for existing in &remote {
            if seen.contains(&(existing.command.kind(), existing.command.name().to_owned())) {
                registered += 1;
            } else if existing.command.kind() == ENTRY_POINT {
                // Carried over: Discord rejects an overwrite that drops it.
                body.push(carried(existing));
            } else {
                registered += 1;
                report.deleted.push(existing.command.name().to_owned());
            }
        }

        let unchanged =
            report.created.is_empty() && report.updated.is_empty() && report.deleted.is_empty();
        if unchanged && !sync.force {
            report.commands = remote.iter().map(registered_command).collect();
            return Ok(report);
        }
        let removing = report.deleted.len();
        if !sync.force && local.is_empty() && registered > 0 {
            return Err(SyncError::EmptyLocal { registered });
        }
        if !sync.force && !sync.allow_mass_delete && removing > 3 && removing * 5 > registered {
            tracing::warn!(
                commands = report.deleted.join(", "),
                "refusing to remove these registered commands, which the local list does not have"
            );
            return Err(SyncError::MassDelete {
                registered,
                removing,
            });
        }
        if sync.dry_run {
            report.commands = remote.iter().map(registered_command).collect();
            return Ok(report);
        }

        let response =
            Request::<RawResponse>::new(self, self.commands_route(application, sync, Method::Put))
                .json(&body)
                .await
                .map_err(|error| {
                    error.with_command_names(|index| {
                        let name = body.get(index)?.get("name")?.as_str()?;
                        Some(name.to_owned())
                    })
                })?;
        report.changed = true;
        report.commands = parse(response.bytes())?
            .iter()
            .map(registered_command)
            .collect();
        Ok(report)
    }

    /// Removes every command of `application` registered in `guild`, or
    /// globally with `None`: for example commands left in a development
    /// guild after a bot moved to global commands. An ordinary sync never
    /// does this, because an empty local command list is refused as a
    /// likely misconfiguration; a [forced](CommandSync::force) sync with an
    /// empty list does.
    ///
    /// The entry point command of an app with an Activity stays, as in every
    /// sync, because Discord rejects an overwrite without it; a global clear
    /// therefore reads the registered commands first. Delete that command by
    /// its ID with `delete_application_command` of [`Http::api`].
    ///
    /// # Errors
    ///
    /// [`HttpError`] when a request fails, for example when the bot is
    /// not in `guild`.
    pub async fn clear_commands(
        &self,
        application: ApplicationId,
        guild: Option<GuildId>,
    ) -> Result<(), HttpError> {
        let sync = CommandSync {
            guild,
            allow_mass_delete: true,
            force: true,
            dry_run: false,
        };
        let mut kept = Vec::<Value>::new();
        if guild.is_none() {
            // discord: developers/interactions/application-commands.mdx,
            // "Entry Point Commands": they are always global.
            let route = self.commands_route(application, &sync, Method::Get);
            let name = "GET /applications/{application_id}/commands";
            let list = Request::<RawResponse>::new(self, route)
                .query("with_localizations", true)
                .await?;
            let remote = parse(list.bytes()).map_err(|_| HttpError::Json {
                route: name.to_owned(),
                source: JsonError::__new(
                    "list of ApplicationCommand",
                    "it is not a list of commands with IDs, so an entry point command among \
                     them could not be kept and nothing was removed",
                ),
                body: list.bytes().clone(),
            })?;
            kept.extend(
                remote
                    .iter()
                    .filter(|remote| remote.command.kind() == ENTRY_POINT)
                    .map(carried),
            );
        }
        Request::<RawResponse>::new(self, self.commands_route(application, &sync, Method::Put))
            .json(&kept)
            .await?;
        Ok(())
    }

    /// The commands of `application` in `guild`, to list and change them while
    /// the bot runs; see [`GuildCommands`].
    pub fn guild_commands(&self, application: ApplicationId, guild: GuildId) -> GuildCommands<'_> {
        GuildCommands {
            http: self,
            application,
            guild,
            own: &[],
        }
    }

    fn commands_route(
        &self,
        application: ApplicationId,
        sync: &CommandSync,
        method: Method,
    ) -> Route {
        match sync.guild {
            None => Route::new(
                method,
                "/applications/{application_id}/commands",
                Major::None,
                RouteKind::Standard,
                join(&[&"/applications/", &application.get(), &"/commands"]),
            ),
            Some(guild) => Route::new(
                method,
                "/applications/{application_id}/guilds/{guild_id}/commands",
                Major::Guild(guild.get()),
                RouteKind::Standard,
                join(&[
                    &"/applications/",
                    &application.get(),
                    &"/guilds/",
                    &guild.get(),
                    &"/commands",
                ]),
            ),
        }
    }
}

/// The commands of one server that the bot changes while it runs, from
/// [`Http::guild_commands`]: for commands a server makes for itself.
///
/// The bot's own commands need none of this: the client registers them when
/// it starts. A use of a command made here reaches the handler given with
/// `ClientBuilder::unknown_command` of the `rda` crate.
///
/// Discord allows 100 slash commands, 15 user commands and 15 message commands
/// per server, next to the global ones, and
/// counts at most 200 newly created commands per server and day.
// discord: developers/interactions/application-commands.mdx, "Registering a
// Command".
///
/// # Examples
///
/// ```no_run
/// use rda_model::command::{CommandKind, CommandOption, CommandSpec};
/// use rda_model::id::{ApplicationId, GuildId};
///
/// # async fn run(http: rda_http::client::Http, application: ApplicationId, guild: GuildId)
/// # -> Result<(), rda_http::commands::SyncError> {
/// let commands = http.guild_commands(application, guild);
/// let rules = CommandSpec::slash("rules", "Shows the rules")
///     .option(CommandOption::string("who", "Who should read them"));
/// commands.set(&rules).await?;
/// for command in commands.list().await? {
///     println!("{} is {}", command.name, command.id.get());
/// }
/// commands.remove(CommandKind::Slash, "rules").await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug)]
pub struct GuildCommands<'a> {
    http: &'a Http,
    application: ApplicationId,
    guild: GuildId,
    /// The bot's own commands, whose names the server cannot take.
    own: &'a [CommandSpec],
}

impl<'a> GuildCommands<'a> {
    /// Refuses commands with the type and name of one of `own`, the bot's own
    /// commands. Discord allows a global command and a server's command of
    /// one name, but then a use of the server's would run the bot's handler.
    /// `ctx.guild_commands()` of the `rda` crate sets it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda_http::commands::SyncError;
    /// use rda_model::command::CommandSpec;
    /// use rda_model::id::{ApplicationId, GuildId};
    ///
    /// # async fn run(http: rda_http::client::Http, application: ApplicationId, guild: GuildId) {
    /// let own = [CommandSpec::slash("ban", "Bans a member")];
    /// let commands = http.guild_commands(application, guild).refusing(&own);
    /// let refused = commands.set(&CommandSpec::slash("ban", "Made by a server")).await;
    /// assert!(matches!(refused, Err(SyncError::Reserved { .. })));
    /// # }
    /// ```
    #[must_use]
    pub fn refusing(mut self, own: &'a [CommandSpec]) -> Self {
        self.own = own;
        self
    }

    fn check_name(&self, command: &CommandSpec) -> Result<(), SyncError> {
        let taken =
            |own: &CommandSpec| own.kind() == command.kind() && own.name() == command.name();
        if self.own.iter().any(taken) {
            return Err(SyncError::Reserved {
                name: command.name().to_owned(),
            });
        }
        Ok(())
    }

    /// The commands this application has registered in the server now, no
    /// matter which process or tool registered them. Its global commands and
    /// the commands of other bots are not among them.
    ///
    /// # Errors
    ///
    /// [`SyncError::Http`] when the request fails, for example when the bot
    /// is not in the server, and [`SyncError::Malformed`].
    pub async fn list(&self) -> Result<Vec<RegisteredCommand>, SyncError> {
        let response = self.request(Method::Get).await?;
        Ok(parse(response.bytes())?
            .iter()
            .map(registered_command)
            .collect())
    }

    /// Creates `command`, or replaces the one of the same type and name,
    /// which keeps its ID. Members see it at once.
    ///
    /// # Errors
    ///
    /// [`SyncError::Invalid`] when `command` breaks one of Discord's limits,
    /// [`SyncError::Reserved`] when the bot has a command of its name (see
    /// [`refusing`](Self::refusing)), else as [`list`](Self::list).
    pub async fn set(&self, command: &CommandSpec) -> Result<RegisteredCommand, SyncError> {
        self.check_name(command)?;
        command.validate().map_err(SyncError::Invalid)?;
        // discord: the same page, "Making a Guild Command": creating a command
        // with the name of an existing one overwrites it.
        let response = self
            .request(Method::Post)
            .json(command.normalized().as_value())
            .await?;
        let created = serde_json::from_slice(response.bytes()).map_err(|_| SyncError::Malformed)?;
        Ok(registered_command(&Remote::read(created)?))
    }

    /// Removes the command `name` of the type `kind`; `false` when the server
    /// has none. The type is needed because a slash command and a menu command
    /// may share a name.
    ///
    /// # Errors
    ///
    /// As [`list`](Self::list), which it calls to find the command's ID. When
    /// the ID is known, `delete_guild_application_command` of
    /// [`Http::api`] needs one request less.
    pub async fn remove(&self, kind: CommandKind, name: &str) -> Result<bool, SyncError> {
        let all = self.list().await?;
        let kind = ApplicationCommandType::from(kind);
        let Some(command) = all
            .iter()
            .find(|command| command.kind == kind && command.name == name)
        else {
            return Ok(false);
        };
        self.http
            .api()
            .delete_guild_application_command(self.application, self.guild, command.id)
            .await?;
        Ok(true)
    }

    /// Makes the server's commands exactly `commands`: what is not among them
    /// is removed, all of them with an empty list. Nothing is sent when they
    /// match already.
    ///
    /// # Errors
    ///
    /// As [`Http::sync_commands`], without its guards against removing many,
    /// and [`SyncError::Reserved`] as for [`set`](Self::set).
    pub async fn replace(&self, commands: &[CommandSpec]) -> Result<SyncReport, SyncError> {
        for command in commands {
            self.check_name(command)?;
        }
        let compared = CommandSync::guild(self.guild).allow_mass_delete();
        match self
            .http
            .sync_commands(self.application, &compared, commands)
            .await
        {
            Err(SyncError::EmptyLocal { .. }) => {
                self.http
                    .sync_commands(self.application, &compared.force(), commands)
                    .await
            }
            done => done,
        }
    }

    fn request(&self, method: Method) -> Request<'_, RawResponse> {
        let sync = CommandSync::guild(self.guild);
        let route = self.http.commands_route(self.application, &sync, method);
        Request::new(self.http, route)
    }
}

/// The registered command `remote` for an overwrite that keeps it as it is.
fn carried(remote: &Remote) -> Value {
    let mut value = remote.command.as_value().clone();
    if let Value::Object(object) = &mut value {
        object.insert("id".into(), remote.id.get().to_string().into());
    }
    value
}

fn registered_command(remote: &Remote) -> RegisteredCommand {
    RegisteredCommand {
        id: remote.id,
        name: remote.command.name().to_owned(),
        kind: remote.command.kind(),
    }
}

/// Reads a command list: each object's ID and normalized form.
fn parse(body: &[u8]) -> Result<Vec<Remote>, SyncError> {
    let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(body) else {
        return Err(SyncError::Malformed);
    };
    items.into_iter().map(Remote::read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_lists_say_what_to_do() {
        let text = SyncError::Duplicate { name: "ban".into() }.to_string();
        assert!(text.contains("`ban`") && text.contains("rename"), "{text}");
        let text = SyncError::EmptyLocal { registered: 4 }.to_string();
        assert!(text.contains("all 4 registered"), "{text}");
        assert!(text.contains("clear_commands"), "{text}");
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        assert_eq!(
            CommandSync::global()
                .allow_mass_delete_if(true)
                .force_if(true)
                .dry_run_if(true),
            CommandSync::global().allow_mass_delete().force().dry_run()
        );
        assert_eq!(
            CommandSync::global()
                .allow_mass_delete()
                .force()
                .dry_run()
                .allow_mass_delete_if(false)
                .force_if(false)
                .dry_run_if(false),
            CommandSync::global()
        );
    }
}
