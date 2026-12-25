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
//! The answers only use what the cache holds, so the bot's own
//! membership and the guild's roles must be cached (they are by default).
//! They avoid requests that would fail and explain why; Discord still
//! has the last word.
//!
//! # Examples
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use rda::model::format::escape_markdown;
//! use rda::prelude::*;
//!
//! /// Bans a member
//! #[command(guild_only, default_permissions = BAN_MEMBERS)]
//! async fn ban(ctx: Ctx, cache: Arc<Cache>, target: Member) -> Result {
//!     // People choose their names: show them as plain text.
//!     let name = escape_markdown(target.display_name());
//!     // The moderator first, then the bot.
//!     if let Some(block) =
//!         target.moderation_block_by(&ctx, &cache, ctx.member()?, ModerationAction::Ban)?
//!     {
//!         bail!("You can't ban {name}: {block}.");
//!     }
//!     ensure!(target.bannable(&ctx, &cache)?, "I can't ban {name}.");
//!     ctx.guild_id()?.ban(&ctx, target.id()).await?;
//!     ctx.reply(format!("Banned {name}.")).await?;
//!     Ok(())
//! }
//! # let _ = ban;
//! ```

use rda_cache::Cache;
use rda_model::guild::MemberData;
use rda_model::permissions::MemberView;
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock};

use crate::context::InteractionContext;
use crate::error::{Error, Result};

/// Moderation predicates for every member type: see the
/// [module docs](self). In the prelude.
///
/// The `ctx` parameter says which guild (the one the interaction came
/// from) and when (the client's clock, for timeouts); `cache` is the
/// client's cache, as a handler gets it with an `Arc<Cache>` parameter.
///
/// Every method fails with
/// [`ErrorKind::PermissionsUnknown`](crate::error::ErrorKind::PermissionsUnknown)
/// when the cache lacks the data for a reliable answer (a user error
/// asking to try again in a moment: the guild is usually still loading),
/// and with the "This only works in a server." user error
/// outside a guild.
///
/// Call these methods, but do not implement the trait: later versions add
/// methods to it.
pub trait ModerationExt: MemberData {
    /// Whether the bot may ban this member: `BAN_MEMBERS`, the member is
    /// neither the bot nor the owner, and the member's highest role is
    /// below the bot's (unless the bot owns the guild).
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn bannable(&self, ctx: &impl InteractionContext, cache: &Cache) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, cache, ModerationAction::Ban)?
            .is_none())
    }

    /// Whether the bot may kick this member: as
    /// [`bannable`](Self::bannable), with `KICK_MEMBERS`.
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn kickable(&self, ctx: &impl InteractionContext, cache: &Cache) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, cache, ModerationAction::Kick)?
            .is_none())
    }

    /// Whether the bot may time this member out (or end their timeout):
    /// as [`bannable`](Self::bannable), with `MODERATE_MEMBERS`, and never
    /// for a member with `ADMINISTRATOR`.
    ///
    /// # Errors
    ///
    /// See the [trait docs](ModerationExt).
    fn moderatable(&self, ctx: &impl InteractionContext, cache: &Cache) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, cache, ModerationAction::Timeout)?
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
    fn manageable(&self, ctx: &impl InteractionContext, cache: &Cache) -> Result<bool> {
        Ok(self
            .moderation_block(ctx, cache, ModerationAction::Manage)?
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
        cache: &Cache,
        action: ModerationAction,
    ) -> Result<Option<ModerationBlock>> {
        cache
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
        cache: &Cache,
        actor: &(impl MemberData + ?Sized),
        action: ModerationAction,
    ) -> Result<Option<ModerationBlock>> {
        cache
            .moderation_by(ctx.guild_id()?, &view(actor), &view(self), action, now(ctx))
            .map_err(Error::permissions_unknown)
    }
}

impl<M: MemberData + ?Sized> ModerationExt for M {}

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
/// async fn kick(ctx: Ctx, cache: Arc<Cache>, target: Member) -> Result {
///     ensure!(
///         can_moderate(&ctx, &cache, ctx.member()?, &target, ModerationAction::Kick)?,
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
    cache: &Cache,
    actor: &(impl MemberData + ?Sized),
    target: &(impl MemberData + ?Sized),
    action: ModerationAction,
) -> Result<bool> {
    Ok(target
        .moderation_block_by(ctx, cache, actor, action)?
        .is_none())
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
