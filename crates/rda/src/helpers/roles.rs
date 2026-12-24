//! Whether a role that someone chose may be handed out.
//!
//! A role menu, a role for new members or a reward for a level is given by
//! the bot, but a person chooses it. Discord checks only the bot when the
//! role is given. A bot that does not check the person lets everyone who
//! may change its settings give themselves any role below the bot's own.
//! [`check_role_choice`] asks both.

use rda_cache::{Cache, RoleBlock};
use rda_model::guild::MemberData;
use rda_model::id::RoleId;
use rda_model::permissions::{MemberView, Permissions};

use crate::context::InteractionContext;
use crate::error::{Error, Result};
use crate::texts::{self, Value};

/// Refuses `role` when the bot cannot give it, or when the member who used
/// `ctx` could not give it themselves: because Discord or an app manages
/// it, for lack of the Manage Roles permission, because it is not below
/// their highest role, or because it has permissions they do not have.
///
/// Check when the role is chosen. Whether the bot can still give it when
/// the time comes is what [`Cache::role_block_for_bot`] answers.
///
/// For answers of your own, use [`Cache::role_block_for_bot`] and
/// [`Cache::role_block_for`], which give the reason as a [`RoleBlock`].
///
/// # Errors
///
/// A [user error](Error::is_user) that names the role and says what stands
/// in the way (the texts have the keys `rda-role-..`, see
/// [`texts`](crate::texts)); one asking to try again in a moment when the
/// server is not in the cache yet; "This only works in a server." outside a
/// guild.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
///
/// use rda::helpers::roles::check_role_choice;
/// use rda::prelude::*;
///
/// /// Chooses the role new members get
/// #[command(guild_only, default_permissions = MANAGE_GUILD)]
/// async fn welcome_role(ctx: Ctx, cache: Arc<Cache>, role: RoleId) -> Result {
///     check_role_choice(&ctx, &cache, role)?;
///     // .. save it ..
///     ctx.reply(format!("New members get {}.", role.mention())).await?;
///     Ok(())
/// }
/// # let _ = welcome_role;
/// ```
pub fn check_role_choice(ctx: &impl InteractionContext, cache: &Cache, role: RoleId) -> Result {
    let guild = ctx.guild_id()?;
    let now = ctx.now().to_wall();
    if let Some(block) = cache
        .role_block_for_bot(guild, role, now)
        .map_err(Error::permissions_unknown)?
    {
        return Err(refusal(block, role, true));
    }
    let member = ctx.member()?;
    let view = MemberView::new(member.id(), member.roles())
        .timed_out_until(member.communication_disabled_until());
    match cache
        .role_block_for(guild, &view, role, now)
        .map_err(Error::permissions_unknown)?
    {
        Some(block) => Err(refusal(block, role, false)),
        None => Ok(()),
    }
}

/// The error for the member who chose `role`; `bot` when it is the bot that
/// cannot give it.
fn refusal(block: RoleBlock, role: RoleId, bot: bool) -> Error {
    let name = role.mention();
    let args = || vec![("role", Value::Text(name.to_string()))];
    match block {
        RoleBlock::MissingPermission if bot => {
            Error::missing_bot_permissions(Permissions::MANAGE_ROLES)
        }
        RoleBlock::MissingPermission => Error::missing_user_permissions(Permissions::MANAGE_ROLES),
        RoleBlock::Managed => Error::user_text_with(
            texts::ROLE_MANAGED,
            &format!("{name} is given by Discord or by an app. Choose another role."),
            args(),
        ),
        RoleBlock::RoleHierarchy if bot => Error::user_text_with(
            texts::ROLE_ABOVE_BOT,
            &format!(
                "{name} is not below my highest role. Move my role above it in the server settings."
            ),
            args(),
        ),
        RoleBlock::RoleHierarchy => Error::user_text_with(
            texts::ROLE_ABOVE_USER,
            &format!("{name} is not below your highest role."),
            args(),
        ),
        RoleBlock::GrantsMore(more) => {
            let mut args = args();
            args.push(("permissions", Value::Text(more.names().to_string())));
            Error::user_text_with(
                texts::ROLE_GRANTS_MORE,
                &format!(
                    "{name} has permissions you do not have yourself: {}.",
                    more.names()
                ),
                args,
            )
        }
        // The enum may grow; the role cannot be used then either.
        _ => Error::user_text(texts::ROLE_UNKNOWN, "This role no longer exists."),
    }
}
