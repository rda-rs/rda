//! The start-up sync of the commands that belong to certain servers, from
//! [`ClientBuilder::guild_commands`](super::ClientBuilder::guild_commands).

use std::future::Future;
use std::pin::Pin;

use rda_http::client::Http;
use rda_http::commands::{CommandSync, RegisteredCommand, SyncError};
use rda_model::command::CommandSpec;
use rda_model::id::{ApplicationId, GuildId};

use super::{Client, Inner, leader, sync_guild};

/// Syncs each server's commands. A server it fails for is logged: the bot
/// may have been removed from it, which must not keep it from starting.
/// `None` when `signal` or a shutdown ended it early.
pub(super) async fn run(
    client: &Client,
    mut signal: Pin<&mut impl Future<Output = ()>>,
    http: &Http,
    application: ApplicationId,
) -> Option<()> {
    let inner = &*client.inner;
    if sync_guild(inner).is_some() {
        // The dev guild got them with the others.
        return Some(());
    }
    let specs = inner.router.guild_specs();
    let mut guilds: Vec<GuildId> = Vec::new();
    for guild in specs.iter().flat_map(|(home, _)| home.all()) {
        if !guilds.contains(&guild) {
            guilds.push(guild);
        }
    }
    for guild in guilds {
        let here = specs.iter().filter(|(home, _)| home.contains(Some(guild)));
        let commands: Vec<CommandSpec> = here.clone().map(|(_, spec)| spec.clone()).collect();
        // As for the commands of the whole bot: a dry run leads nobody.
        let leadership = leader::Leadership::new(
            &inner.settings.command_sync,
            application,
            Some(guild),
            &commands,
        )
        .filter(|_| inner.dry_run.is_none());
        let work = sync(
            inner,
            http,
            application,
            guild,
            &commands,
            leadership.as_ref(),
        );
        let Some(synced) = client.unless_stopped(signal.as_mut(), work).await else {
            if let Some(leadership) = &leadership {
                leadership.give_up().await;
            }
            return None;
        };
        match synced {
            Ok(mut registered) => {
                // A command of several servers has an ID in each, so it has
                // none to mention it by everywhere.
                registered.retain(|command| {
                    here.clone().any(|(home, spec)| {
                        home.all().count() == 1
                            && spec.name() == command.name
                            && command.kind == spec.kind().into()
                    })
                });
                inner.command_ids.add_of_guild(&registered);
                tracing::info!(%guild, commands = commands.len(), "synced the commands of a server");
            }
            Err(error) => tracing::warn!(
                %guild,
                %error,
                "the commands that belong to this server could not be synced; is the bot in it?"
            ),
        }
    }
    Some(())
}

/// Makes `commands` the commands of `guild`, unless `leadership` says that
/// another process does. Returns those Discord has afterwards.
async fn sync(
    inner: &Inner,
    http: &Http,
    application: ApplicationId,
    guild: GuildId,
    commands: &[CommandSpec],
    leadership: Option<&leader::Leadership>,
) -> Result<Vec<RegisteredCommand>, SyncError> {
    let claim = match leadership {
        Some(leadership) => leadership.claim().await,
        None => leader::Claim::Alone,
    };
    // Set when the other processes wait for the result.
    let leading = leadership.filter(|_| matches!(claim, leader::Claim::Lead));
    match claim {
        leader::Claim::Lead | leader::Claim::Alone => {}
        leader::Claim::Follow(Some(registered)) => return Ok(registered),
        leader::Claim::Follow(None) => return http.guild_commands(application, guild).list().await,
    }
    let work = async {
        if inner.router.handles_unknown_commands() {
            return add(inner, http, application, guild, commands).await;
        }
        let sync = CommandSync::guild(guild)
            .allow_mass_delete_if(inner.settings.allow_mass_delete)
            .dry_run_if(inner.dry_run.is_some());
        let report = http.sync_commands(application, &sync, commands).await;
        report.map(|report| report.commands)
    };
    let Some(leadership) = leading else {
        return work.await;
    };
    let result = leadership.hold(work).await;
    match &result {
        Ok(registered) => leadership.publish(registered).await,
        Err(_) => leadership.give_up().await,
    }
    result
}

/// Creates and updates `commands` one by one, for a bot whose servers have
/// commands that are made at run time: a full sync would remove those.
async fn add(
    inner: &Inner,
    http: &Http,
    application: ApplicationId,
    guild: GuildId,
    commands: &[CommandSpec],
) -> Result<Vec<RegisteredCommand>, SyncError> {
    // Only compares, so a restart costs one request.
    let compare = CommandSync::guild(guild).force().dry_run();
    let report = http.sync_commands(application, &compare, commands).await?;
    let mut registered = report.commands;
    if inner.dry_run.is_some() {
        return Ok(registered);
    }
    let own = http.guild_commands(application, guild);
    for spec in commands {
        let is_named = |name: &String| name == spec.name();
        if !report.created.iter().chain(&report.updated).any(is_named) {
            continue;
        }
        let set = own.set(spec).await?;
        registered.retain(|old| (old.kind, &old.name) != (set.kind, &set.name));
        registered.push(set);
    }
    Ok(registered)
}
