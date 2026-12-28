//! Whether the bot, or the moderator who used a command, may kick, ban,
//! time out or manage a member.
//!
//! Moderation commands check two things before they act: that the *bot*
//! can do it (otherwise Discord refuses the request) and that the
//! *moderator* may (Discord does not check that for the bot's requests,
//! so a moderator could otherwise use the bot to act on someone above
//! them). [`ModerationExt`] answers both for any member type (an
//! interaction's [`Member`](crate::interaction::resolved::Member), a
//! cached member, an event's member), from the cache's copy of the
//! guild:
//!
//! - [`check_target`]: both questions in one line; when the answer is no, the
//!   user is told why.
//! - [`bannable`](ModerationExt::bannable),
//!   [`kickable`](ModerationExt::kickable),
//!   [`moderatable`](ModerationExt::moderatable) (timeouts) and
//!   [`manageable`](ModerationExt::manageable) (nickname and roles):
//!   whether the bot may, as a `bool`.
//! - [`moderation_block`](ModerationExt::moderation_block): why the bot
//!   may not, as a [`ModerationBlock`] to word a message from.
//! - [`moderation_block_by`](ModerationExt::moderation_block_by) and
//!   [`can_moderate`]: the same for another member, usually the moderator
//!   ([`Ctx::member`](crate::interaction::ctx::Ctx::member)).
//!
//! The rules (oneself, the owner, the action's permission,
//! Administrator and timeouts, the role hierarchy) are those of
//! [`rda_model::permissions::moderation`].
//!
//! The methods only use what the cache holds, so the bot's own
//! membership and the guild's roles must be cached (they are by default).
//! They avoid requests that would fail and explain why; Discord still
//! has the last word.
//!
//! # Examples
//!
//! ```no_run
//! use rda::helpers::moderation::check_target;
//! use rda::prelude::*;
//!
//! /// Bans a member
//! #[command(guild_only, default_permissions = BAN_MEMBERS)]
//! async fn ban(ctx: Ctx, target: Member) -> Result {
//!     check_target(&ctx, &target, ModerationAction::Ban).await?;
//!     ctx.guild_id()?.ban(&ctx, target.id()).await?;
//!     ctx.reply(format!("Banned {}.", target.mention())).await?;
//!     Ok(())
//! }
//! # let _ = ban;
//! ```

use rda_model::guild::MemberData;
use rda_model::id::UserId;
use rda_model::permissions::MemberView;
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock};

use crate::context::InteractionContext;
use crate::error::{Error, Result};
use crate::texts::{self, Value};

/// Moderation predicates for every member type: see the
/// [module docs](self). In the prelude.
///
/// The `ctx` parameter says which guild (the one the interaction came
/// from) and when (the client's clock, for timeouts), and has the client's
/// cache.
///
/// Every method fails with
/// [`ErrorKind::PermissionsUnknown`](crate::error::ErrorKind::PermissionsUnknown)
/// when the cache lacks the data for a reliable answer (a user error
/// asking to try again in a moment: the guild is usually still loading),
/// with the "This only works in a server." user error outside a guild, and
/// with an internal error when the bot has no cache, such as in HTTP mode.
/// [`check_target`] also answers then.
///
/// Every [`MemberData`] has these methods.
pub trait ModerationExt: MemberData {
    /// Whether the bot may ban this member: `BAN_MEMBERS`, the member is
    /// neither the bot nor the owner, and the member's highest role is
    /// below the bot's (unless the bot owns the guild).
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn bannable(&self, ctx: &impl InteractionContext) -> Result<bool> {
        Ok(self.moderation_block(ctx, ModerationAction::Ban)?.is_none())
    }

    /// Whether the bot may kick this member: as
    /// [`bannable`](Self::bannable), with `KICK_MEMBERS`.
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn kickable(&self, ctx: &impl InteractionContext) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, ModerationAction::Kick)?
            .is_none())
    }

    /// Whether the bot may time this member out (or end their timeout):
    /// as [`bannable`](Self::bannable), with `MODERATE_MEMBERS`, and never
    /// for a member with `ADMINISTRATOR`.
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn moderatable(&self, ctx: &impl InteractionContext) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, ModerationAction::Timeout)?
            .is_none())
    }

    /// Whether the bot outranks this member, so it may change their
    /// nickname or roles: the member is neither the bot nor the owner,
    /// and their highest role is below the bot's (unless the bot owns
    /// the guild). The permission for the change itself
    /// (`MANAGE_NICKNAMES`, `MANAGE_ROLES`) is not checked.
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn manageable(&self, ctx: &impl InteractionContext) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, ModerationAction::Manage)?
            .is_none())
    }

    /// Why the bot may not do `action` to this member: `None` if nothing
    /// stands in the way, otherwise the first [`ModerationBlock`], for a
    /// message such as "I can't ban the server owner.".
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn moderation_block(
        &self,
        ctx: &impl InteractionContext,
        action: ModerationAction,
    ) -> Result<Option<ModerationBlock>> {
        ctx.cache()?
            .moderation_by_bot(ctx.guild_id()?, &view(self), action, now(ctx))
            .map_err(Error::permissions_unknown)
    }

    /// Why member `actor` (usually the moderator,
    /// [`ctx.member()`](crate::interaction::ctx::Ctx::member)) may not do
    /// `action` to this member: `None` if nothing stands in the way,
    /// otherwise the first [`ModerationBlock`].
    ///
    /// Check the moderator as well as the bot: Discord only checks the
    /// bot, so without this a moderator could use the bot on a member
    /// whose role is above their own.
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn moderation_block_by(
        &self,
        ctx: &impl InteractionContext,
        actor: &(impl MemberData + ?Sized),
        action: ModerationAction,
    ) -> Result<Option<ModerationBlock>> {
        ctx.cache()?
            .moderation_by(ctx.guild_id()?, &view(actor), &view(self), action, now(ctx))
            .map_err(Error::permissions_unknown)
    }
}

impl<M: MemberData + ?Sized> ModerationExt for M {}

/// Refuses `action` on `target` unless both the member who used `ctx` and
/// the bot may do it: nobody acts on themselves or on the owner, only on
/// members below their own highest role, and only with the permission the
/// action needs.
///
/// Discord checks the bot, but does not know who asked it: without this a
/// moderator could use the bot on someone above them.
///
/// The guild's roles come from the client's cache. A bot without one, such
/// as in HTTP mode, asks its external store or Discord instead; see
/// [`resolve`](crate::resolve). For answers of your own, use
/// [`Resolver::moderation_block_for`] and
/// [`Resolver::moderation_block_for_bot`], or the methods of
/// [`ModerationExt`], which give the reason as a [`ModerationBlock`].
///
/// [`Resolver::moderation_block_for`]: crate::resolve::Resolver::moderation_block_for
/// [`Resolver::moderation_block_for_bot`]: crate::resolve::Resolver::moderation_block_for_bot
///
/// # Errors
///
/// A [user error](Error::is_user) that says what stands in the way (the
/// texts have the keys `rda-target-..`, see [`crate::texts`]); "This only
/// works in a server." outside a guild. The REST error when the server has
/// to be asked for and Discord does not say.
///
/// # Examples
///
/// ```no_run
/// use rda::helpers::moderation::check_target;
/// use rda::prelude::*;
///
/// /// Kicks a member
/// #[command(guild_only, permissions = KICK_MEMBERS)]
/// async fn kick(ctx: Ctx, target: Member) -> Result {
///     check_target(&ctx, &target, ModerationAction::Kick).await?;
///     ctx.guild_id()?.kick(&ctx, target.id()).await?;
///     ctx.reply(format!("Kicked {}.", target.mention())).await?;
///     Ok(())
/// }
/// # let _ = kick;
/// ```
pub async fn check_target(
    ctx: &impl InteractionContext,
    target: &(impl MemberData + ?Sized),
    action: ModerationAction,
) -> Result {
    let guild = ctx.guild_id()?;
    let resolver = ctx.resolve();
    let moderator = ctx.member()?;
    if let Some(block) = resolver
        .moderation_block_for(guild, moderator, target, action)
        .await?
    {
        return Err(refusal(&block, target.id(), false));
    }
    match resolver
        .moderation_block_for_bot(guild, target, action)
        .await?
    {
        Some(block) => Err(refusal(&block, target.id(), true)),
        None => Ok(()),
    }
}

/// The error for the member who wanted to act on `target`; `bot` when it is
/// the bot that cannot.
fn refusal(block: &ModerationBlock, target: UserId, bot: bool) -> Error {
    let name = target.mention();
    let args = || vec![("member", Value::Text(name.to_string()))];
    match block {
        ModerationBlock::TargetIsSelf if bot => {
            Error::user_text(texts::TARGET_IS_BOT, "I cannot do that to myself.")
        }
        ModerationBlock::TargetIsSelf => {
            Error::user_text(texts::TARGET_IS_YOU, "You cannot do that to yourself.")
        }
        ModerationBlock::TargetIsOwner => Error::user_text(
            texts::TARGET_IS_OWNER,
            "Nobody can do that to the owner of the server.",
        ),
        ModerationBlock::MissingPermission(missing) if bot => {
            Error::missing_bot_permissions(*missing)
        }
        ModerationBlock::MissingPermission(missing) => Error::missing_user_permissions(*missing),
        ModerationBlock::TargetIsAdministrator => Error::user_text_with(
            texts::TARGET_IS_ADMINISTRATOR,
            &format!("{name} is an administrator, whom nobody can time out."),
            args(),
        ),
        ModerationBlock::RoleHierarchy { .. } if bot => Error::user_text_with(
            texts::TARGET_ABOVE_BOT,
            &format!(
                "The highest role of {name} is not below mine. Move my role above it in the \
                 server settings."
            ),
            args(),
        ),
        ModerationBlock::RoleHierarchy { .. } => Error::user_text_with(
            texts::TARGET_ABOVE_USER,
            &format!("The highest role of {name} is not below yours."),
            args(),
        ),
        // The enum may grow; the action is refused then too.
        other => Error::user(format!("This cannot be done to {name}: {other}.")),
    }
}

/// Whether member `actor` may do `action` to member `target`, as a
/// `bool`: [`ModerationExt::moderation_block_by`] without the reason.
///
/// # Errors
///
/// See the [`ModerationExt`] docs.
///
/// # Examples
///
/// ```no_run
/// use std::sync::Arc;
///
/// use rda::helpers::moderation::can_moderate;
/// use rda::prelude::*;
///
/// /// Kicks a member
/// #[command(guild_only, default_permissions = KICK_MEMBERS)]
/// async fn kick(ctx: Ctx, target: Member) -> Result {
///     ensure!(
///         can_moderate(&ctx, ctx.member()?, &target, ModerationAction::Kick)?,
///         "You can't kick {}.",
///         target.display_name()
///     );
///     ctx.guild_id()?.kick(&ctx, target.id()).await?;
///     Ok(())
/// }
/// # let _ = kick;
/// ```
pub fn can_moderate(
    ctx: &impl InteractionContext,
    actor: &(impl MemberData + ?Sized),
    target: &(impl MemberData + ?Sized),
    action: ModerationAction,
) -> Result<bool> {
    Ok(target.moderation_block_by(ctx, actor, action)?.is_none())
}

/// The permission view of `member`, with its timeout.
fn view<M: MemberData + ?Sized>(member: &M) -> MemberView<'_> {
    MemberView::new(member.id(), member.roles())
        .timed_out_until(member.communication_disabled_until())
}

/// The current time by the client's clock.
fn now(ctx: &impl InteractionContext) -> rda_base::time::Wall {
    ctx.http().clock().wall()
}
