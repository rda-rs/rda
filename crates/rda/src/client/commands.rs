//! Telling Discord the commands of a bot.

use rda_http::client::Http;
use rda_http::commands::CommandSync;
use rda_model::command::{CommandKind, CommandSpec};
use rda_model::id::{ApplicationId, GuildId};

use super::{Client, Inner, leader, start_up};
use crate::error::{Error, Result};

impl Client {
    /// The commands a sync registers. Discord accepts an entry point
    /// command only globally, so a development guild gets the other ones.
    pub(super) fn synced_commands(&self) -> std::borrow::Cow<'_, [CommandSpec]> {
        let commands = self.inner.commands.as_slice();
        if sync_guild(&self.inner).is_none() {
            return commands.into();
        }
        let of_guilds = self.inner.router.guild_specs().iter();
        commands
            .iter()
            .chain(of_guilds.map(|(_, spec)| spec))
            .filter(|spec| spec.kind() != CommandKind::EntryPoint)
            .cloned()
            .collect::<Vec<_>>()
            .into()
    }

    /// Registers the bot's commands, or, when `leadership` says that
    /// another process does, reads their IDs. Dropped half-way, it leaves
    /// the leases of `leadership` to be given up.
    pub(super) async fn sync_commands(
        &self,
        start: &start_up::StartUp<'_>,
        http: &Http,
        application: ApplicationId,
        leadership: Option<&leader::Leadership>,
    ) -> Result {
        let inner = &self.inner;
        let commands = self.synced_commands();
        let mut sync = match sync_guild(inner) {
            Some(guild) => CommandSync::guild(guild),
            None => CommandSync::global(),
        };
        if inner.settings.allow_mass_delete {
            sync = sync.allow_mass_delete();
        }
        if inner.dry_run.is_some() {
            // Compares and reports, changes nothing (the change would be
            // refused anyway).
            sync = sync.dry_run();
        }
        // Without commands there is nothing to sync, and an empty list would
        // be refused anyway: the registered commands stay, unless the owner
        // asked to clear them.
        let sync = match (commands.is_empty(), inner.settings.clear_commands_if_none) {
            (false, _) => sync,
            (true, true) => sync.force(),
            (true, false) => {
                tracing::info!(
                    "no commands are registered; the commands on Discord stay as they are"
                );
                return Ok(());
            }
        };
        let claim = match leadership {
            Some(leadership) => leadership.claim().await,
            None => leader::Claim::Alone,
        };
        // Set when the other processes wait for the result.
        let leading = leadership.filter(|_| matches!(claim, leader::Claim::Lead));
        if let leader::Claim::Follow(registered) = claim {
            // Without IDs the leader has not recorded them (yet).
            return match registered {
                Some(registered) => {
                    inner.command_ids.replace(&registered);
                    Ok(())
                }
                None => read_command_ids(inner, start, http, application, sync, &commands).await,
            };
        }
        let work = start.repeat("syncing the commands", start_up::sync_class, || {
            http.sync_commands(application, &sync, &commands)
        });
        let synced = match leading {
            Some(leadership) => leadership.hold(work).await,
            None => work.await,
        };
        let report = match synced {
            Ok(report) => report,
            Err(error) => {
                if let Some(leadership) = leading {
                    leadership.give_up().await;
                }
                if !matches!(error, rda_http::commands::SyncError::MassDelete { .. }) {
                    return Err(sync_failed(error, sync_guild(inner)));
                }
                // An older build after a rollback, or a build that lost
                // commands by mistake: a bot that answers what it can beats
                // one that is down.
                tracing::error!(
                    %error,
                    guild = ?sync_guild(inner),
                    "the commands were not synced; the bot starts with the registered ones. If \
                     removing them is intended, call \
                     `ClientBuilder::allow_command_mass_delete`, or run \
                     `rda commands sync --apply --allow-delete`"
                );
                return read_command_ids(inner, start, http, application, sync, &commands).await;
            }
        };
        inner.command_ids.replace(&report.commands);
        if let Some(leadership) = leading {
            leadership.publish(&report.commands).await;
        }
        tracing::info!(
            commands = commands.len(),
            guild = ?sync_guild(inner),
            "synced the commands"
        );
        if sync_guild(inner).is_some() {
            dev_guild_globals(inner, http, application).await?;
        }
        Ok(())
    }
}

/// Reads the IDs of the registered commands for `commands`, changing
/// nothing on Discord.
async fn read_command_ids(
    inner: &Inner,
    start: &start_up::StartUp<'_>,
    http: &Http,
    application: rda_model::id::ApplicationId,
    sync: CommandSync,
    commands: &[CommandSpec],
) -> Result {
    let sync = sync.force().dry_run();
    let report = start
        .repeat(
            "reading the registered commands",
            start_up::sync_class,
            || http.sync_commands(application, &sync, commands),
        )
        .await
        .map_err(|error| Error::from(error).context("reading the registered commands"))?;
    inner.command_ids.replace(&report.commands);
    Ok(())
}

/// After a sync to the dev guild: warns about global commands, which the
/// guild shows next to its own ([`DevMode::GuildOnly`]), or removes them
/// ([`DevMode::ClearGlobal`]).
async fn dev_guild_globals(
    inner: &Inner,
    http: &Http,
    application: rda_model::id::ApplicationId,
) -> Result {
    match inner.settings.dev_mode {
        DevMode::GuildOnly => {
            // Only a hint: a failed read must not stop startup.
            if let Ok(globals) = http.api().list_application_commands(application).await
                && !globals.is_empty()
            {
                tracing::warn!(
                    global = globals.len(),
                    "the dev guild also shows the bot's {} global command(s) next to its own; \
                     remove them with `.dev_mode(DevMode::ClearGlobal)` or \
                     `Http::clear_commands`",
                    globals.len()
                );
            }
        }
        DevMode::ClearGlobal if inner.dry_run.is_some() => {
            tracing::info!("dry run: the global commands are not cleared (dev mode `ClearGlobal`)");
        }
        DevMode::ClearGlobal => {
            // Keeps an Activity's entry point command, which Discord
            // refuses to remove in an overwrite.
            let entry_points: Vec<_> = inner
                .commands
                .iter()
                .filter(|spec| spec.kind() == CommandKind::EntryPoint)
                .cloned()
                .collect();
            let sync = CommandSync::global().force().allow_mass_delete();
            http.sync_commands(application, &sync, &entry_points)
                .await
                .map_err(|error| Error::from(error).context("clearing the global commands"))?;
            tracing::info!("cleared the global commands (dev mode `ClearGlobal`)");
        }
    }
    Ok(())
}

/// What a debug build that syncs its commands to the
/// [dev guild](super::ClientBuilder::dev_guild) does with the bot's global
/// commands. A guild shows both its own and the global commands, so a dev
/// guild of a bot that also has global commands lists each twice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DevMode {
    /// Syncs to the dev guild and leaves the global commands alone,
    /// logging a warning when there are any. The default: the global
    /// commands may be what the bot's users use.
    #[default]
    GuildOnly,
    /// Syncs to the dev guild and removes every global command (except an
    /// Activity's entry point command). Only for a development
    /// application that no one else uses.
    ClearGlobal,
}

/// The error of a start-up command sync that failed with `error`, saying
/// what to change where the bot's setup is the cause.
pub(super) fn sync_failed(error: rda_http::commands::SyncError, guild: Option<GuildId>) -> Error {
    use rda_http::error::codes;

    let Some(guild) = guild else {
        return Error::from(error).context("syncing the commands");
    };
    let error = Error::from(error);
    // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON Error
    // Codes": 50001 is missing access, 10004 an unknown guild.
    if matches!(
        error.discord_code(),
        Some(codes::MISSING_ACCESS | codes::UNKNOWN_GUILD)
    ) {
        return error.into_setup().context(format!(
            "syncing the commands to the dev guild {guild} (from `dev_guild` or \
             `RDA_DEV_GUILD`; check that this is the ID of your test server and that the bot is \
             in it)"
        ));
    }
    error.context(format!("syncing the commands to the dev guild {guild}"))
}

/// The guild commands are synced to, or `None` for global commands.
pub(super) fn sync_guild(inner: &Inner) -> Option<GuildId> {
    inner.dev_guild.filter(|_| cfg!(debug_assertions))
}

/// The run mode from `RDA_MODE`, for a client without a configuration.
pub(super) fn mode_from_env() -> std::result::Result<Option<crate::config::Mode>, String> {
    Ok(crate::run_mode::dry_run_from_env()?.map(|dry_run| {
        if dry_run {
            crate::config::Mode::DryRun
        } else {
            crate::config::Mode::Live
        }
    }))
}
