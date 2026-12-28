//! A server's command permission overwrites (Server Settings >
//! Integrations), applied to prefix uses.
//!
//! Discord applies these overwrites to the slash form of a command, but a
//! message reaches the bot whatever they say. The rules Discord combines
//! them by (user over role over `@everyone`, channel over all channels,
//! command over application) are not part of its API documentation, so
//! the framework does not try to reproduce them. It refuses instead: a
//! prefix use is turned away when *any* overwrite of the command, or of
//! the whole application, denies the invoking user, one of their roles,
//! `@everyone`, the channel (or a thread's parent) or all channels. Allow
//! overwrites never grant anything here; `default_permissions` still
//! applies as a permission requirement. Administrators pass, as on
//! Discord.
//!
//! That can refuse a use Discord would allow (`@everyone` denied, a
//! moderator role allowed): such users are told to use the slash
//! command, which Discord decides for exactly.
//!
//! A command that is used from messages only (`prefix_only`) is not known
//! to Discord, so only the overwrites of the whole application apply.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::command::CommandKind;
use rda_model::gateway::MessageCreate;
use rda_model::id::{ApplicationId, ChannelId, GuildId};
use rda_model::interaction::{ApplicationCommandPermissionType, CommandPermissions};

use crate::error::{Error, Result};
use crate::interaction::ctx::Ctx;
use crate::interaction::mention::CommandIds;
use crate::texts;

/// How long a server's overwrites are trusted without a change event.
/// `APPLICATION_COMMAND_PERMISSIONS_UPDATE` clears a server's entry at
/// once; the limit covers a missed event.
const FRESH_FOR: Duration = Duration::from_secs(60);

/// The text for overwrites that cannot be read right now.
const UNCHECKED: &str = "This is temporarily unavailable. Please try again later.";

/// The text for a command without a slash form that is denied.
const DENIED: &str = "This server does not let you use this command here.";

/// A server's overwrites and when they were fetched.
type Known = HashMap<GuildId, (Mono, Arc<Vec<CommandPermissions>>)>;

/// The overwrites of the servers prefix commands were used in, fetched on
/// first use and kept for [`FRESH_FOR`].
#[derive(Default)]
pub(crate) struct Overwrites {
    /// The application ID, learned from `READY`; 0 until then.
    application: AtomicU64,
    servers: Mutex<Known>,
}

impl Overwrites {
    /// Records the application ID from `READY`.
    pub(crate) fn set_application(&self, application: ApplicationId) {
        self.application.store(application.get(), Ordering::Relaxed);
    }

    /// Forgets what is known about `guild`, after Discord reported a
    /// change there.
    pub(crate) fn forget(&self, guild: GuildId) {
        self.lock().remove(&guild);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Known> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Refuses the prefix use of the command `name` in `ctx` when an
    /// overwrite denies it (see the [module documentation](self)). Uses
    /// outside servers pass. `prefix_only` says that the command has no
    /// slash form.
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// when an overwrite denies the use (another user error for a command
    /// without a slash form), and a "temporarily unavailable"
    /// user error when the overwrites cannot be read: authority is never
    /// assumed.
    pub(crate) async fn check(&self, ctx: &Ctx, name: &str, prefix_only: bool) -> Result {
        let Some(message) = ctx.origin().message() else {
            return Ok(());
        };
        let Some(guild) = message.guild_id else {
            return Ok(());
        };
        let overwrites = self.of(ctx, guild).await?;
        let command = ctx
            .state::<CommandIds>()
            .ok()
            .and_then(|ids| ids.get(CommandKind::Slash, name));
        let application = self.application.load(Ordering::Relaxed);
        // When the ID of a slash command is unknown, any command's
        // overwrites might be its own.
        let applies = |entry: &&CommandPermissions| {
            entry.id.get() == application
                || !prefix_only && command.is_none_or(|id| entry.id.get() == id.get())
        };
        let mut channel_denies = Vec::new();
        let mut member_denied = false;
        for entry in overwrites.iter().filter(applies) {
            for overwrite in entry
                .permissions
                .iter()
                .filter(|overwrite| !overwrite.permission)
            {
                let id = overwrite.id.get();
                match overwrite.kind {
                    ApplicationCommandPermissionType::Role => {
                        // discord: developers/interactions/application-commands.mdx,
                        // "Application Command Permissions Constants": the
                        // guild ID stands for `@everyone`.
                        member_denied |= id == guild.get()
                            || message.member.as_ref().is_some_and(|member| {
                                member.roles.iter().any(|role| role.get() == id)
                            });
                    }
                    ApplicationCommandPermissionType::User => {
                        member_denied |= id == message.author.id.get();
                    }
                    ApplicationCommandPermissionType::Channel => channel_denies.push(id),
                    // An overwrite of a kind this version does not know
                    // may deny: refuse.
                    _ => member_denied = true,
                }
            }
        }
        let denied = member_denied || channel_denied(ctx, message, guild, &channel_denies);
        if denied && !is_administrator(ctx, message) {
            return Err(if prefix_only {
                Error::user_text(texts::COMMAND_DENIED, DENIED)
            } else {
                Error::needs_interaction()
            });
        }
        Ok(())
    }

    /// The overwrites of `guild`, from memory while fresh.
    async fn of(&self, ctx: &Ctx, guild: GuildId) -> Result<Arc<Vec<CommandPermissions>>> {
        let now = ctx.http().clock().mono();
        if let Some((fetched, overwrites)) = self.lock().get(&guild)
            && now.saturating_duration_since(*fetched) < FRESH_FOR
        {
            return Ok(Arc::clone(overwrites));
        }
        let unchecked = || Error::user_text(texts::TEMPORARILY_UNAVAILABLE, UNCHECKED);
        let application =
            ApplicationId::new(self.application.load(Ordering::Relaxed)).ok_or_else(unchecked)?;
        // discord: developers/interactions/application-commands.mdx, "Get
        // Guild Application Command Permissions": readable with the bot
        // token (only editing needs a Bearer token).
        let fetched = match ctx
            .http()
            .api()
            .list_guild_application_command_permissions(application, guild)
            .await
        {
            Ok(overwrites) => overwrites,
            // No overwrites were ever set in the server.
            Err(error) if error.status() == Some(404) => Vec::new(),
            Err(error) => {
                tracing::warn!(%error, guild = guild.get(), "the command permissions of a server could not be read; prefix uses there are refused");
                return Err(unchecked());
            }
        };
        let fetched = Arc::new(fetched);
        self.lock().insert(guild, (now, Arc::clone(&fetched)));
        Ok(fetched)
    }
}

/// Whether one of the channel overwrites `denies` covers the message's
/// channel: the channel itself, all channels, or the parent of a thread.
/// When the cache cannot tell whether the channel is a thread of a denied
/// channel, it counts as denied.
fn channel_denied(ctx: &Ctx, message: &MessageCreate, guild: GuildId, denies: &[u64]) -> bool {
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Permissions Constants": `guild_id - 1` stands
    // for all channels; and "any command permissions for a channel will
    // apply to the threads it contains".
    let all_channels = guild.get() - 1;
    let channel = message.channel_id;
    if denies
        .iter()
        .any(|&id| id == all_channels || id == channel.get())
    {
        return true;
    }
    if denies.is_empty() {
        return false;
    }
    match thread_parent(ctx, guild, channel) {
        Some(Some(parent)) => denies.contains(&parent.get()),
        Some(None) => false,
        None => true,
    }
}

/// The parent of `channel` if it is a thread (`Some(Some(..))`),
/// `Some(None)` if it is a known channel that is not, `None` when the
/// cache does not know.
#[cfg(feature = "cache")]
fn thread_parent(ctx: &Ctx, guild: GuildId, channel: ChannelId) -> Option<Option<ChannelId>> {
    let cache = crate::interaction::ctx::cache_from(ctx.states()).ok()?;
    let guild = cache.guild(guild)?;
    if guild.structure().channel(channel).is_some() {
        return Some(None);
    }
    guild.thread(channel).map(|thread| thread.parent_id)
}

#[cfg(not(feature = "cache"))]
fn thread_parent(_: &Ctx, _: GuildId, _: ChannelId) -> Option<Option<ChannelId>> {
    None
}

/// Whether the author has Administrator in the channel, which passes every
/// overwrite on Discord; unknown counts as no.
fn is_administrator(ctx: &Ctx, message: &MessageCreate) -> bool {
    super::dispatch::member_permissions(ctx, message)
        .is_ok_and(|granted| granted.contains(rda_model::permissions::Permissions::ADMINISTRATOR))
}
