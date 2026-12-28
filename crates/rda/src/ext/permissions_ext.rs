//! Reading a set of permissions.

use rda_model::permissions::Permissions;

use crate::setup::IntoCommands;

/// A least-privilege bot invite: [`Permissions::from_commands`] collects
/// the `bot_permissions` of a set of commands.
///
/// `Permissions` comes from `rda-model`, which knows nothing about
/// commands, so this is an extension trait; the [prelude](crate::prelude)
/// brings it into scope. A [`Router`](crate::interaction::router::Router)
/// that already has the commands registered answers the same with
/// [`Router::bot_permissions`](crate::interaction::router::Router::bot_permissions).
///
/// # Examples
///
/// The permissions for the bot's invite link, from the commands it
/// registers:
///
/// ```
/// use rda::prelude::*;
/// use rda_http::oauth::AuthorizationUrl;
/// use rda_model::id::ApplicationId;
///
/// /// Bans a member
/// #[command(guild_only, bot_permissions = BAN_MEMBERS)]
/// async fn ban(ctx: Ctx) -> Result {
///     ctx.reply("Banned").await?;
///     Ok(())
/// }
///
/// /// Clears messages
/// #[command(bot_permissions = MANAGE_MESSAGES | READ_MESSAGE_HISTORY)]
/// async fn purge(ctx: Ctx) -> Result {
///     ctx.reply("Purged").await?;
///     Ok(())
/// }
///
/// let commands = (ban, purge);
/// let permissions = Permissions::from_commands(&commands);
/// assert_eq!(
///     permissions,
///     Permissions::BAN_MEMBERS | Permissions::MANAGE_MESSAGES | Permissions::READ_MESSAGE_HISTORY
/// );
///
/// let app = ApplicationId::new(157730590492196864).unwrap();
/// let invite = AuthorizationUrl::bot(app).permissions(permissions).build()?;
/// assert!(invite.contains(&format!("permissions={}", permissions.bits())));
/// // Then register the same commands: `.commands(commands)`.
/// # Ok::<(), rda_http::oauth::AuthorizationUrlError>(())
/// ```
///
/// Only RDA implements this trait.
pub trait PermissionsExt: crate::sealed::Sealed {
    /// The union of the `bot_permissions` of `commands` (one command or a
    /// tuple, as [`ClientBuilder::commands`]
    /// takes), with every subcommand's and group's included: what to
    /// request in the bot's invite link so that each command has what it
    /// declared, and nothing more.
    ///
    /// Only declared requirements count. Permissions a handler needs but
    /// does not declare (with `bot_permissions` or the builder method of
    /// the same name) are not included, and `user_permissions` never are:
    /// they describe the user, not the bot. Creating emoji, stickers,
    /// soundboard sounds and scheduled events needs
    /// `CREATE_GUILD_EXPRESSIONS` and `CREATE_EVENTS`, not the matching
    /// `MANAGE_*` permissions; declare those.
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::commands`]: crate::client::ClientBuilder::commands"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::commands`]: crate#feature-flags"
    )]
    fn from_commands(commands: &impl IntoCommands) -> Permissions;
}

impl PermissionsExt for Permissions {
    fn from_commands(commands: &impl IntoCommands) -> Permissions {
        commands.bot_permissions()
    }
}
