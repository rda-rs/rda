//! Cookbook: `/ban`, `/kick` and `/timeout`, each confirmed with buttons
//! first, with the reason in the audit log, visible by default only to
//! members with the matching permission, and refused for members the
//! moderator or the bot does not outrank.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_moderation
//! ```

use std::sync::Arc;

use rda::model::format::TimestampStyle;
use rda::prelude::*;

/// Fails with a message for the moderator unless both they and the bot
/// may do `action` to `target`: nobody acts on themselves or on the
/// owner, and only on members below their own highest role. Discord
/// checks the bot's rank itself, but not the moderator's.
fn check_target(ctx: &Ctx, cache: &Cache, target: &Member, action: ModerationAction) -> Result {
    let name = target.display_name();
    if let Some(block) = target.moderation_block_by(ctx, cache, ctx.member()?, action)? {
        rda::bail!(
            "{}",
            match block {
                ModerationBlock::TargetIsSelf => "You cannot do that to yourself.".to_owned(),
                ModerationBlock::TargetIsOwner =>
                    "Nobody can do that to the server owner.".to_owned(),
                ModerationBlock::RoleHierarchy { .. } =>
                    format!("{name} has a role as high as or higher than yours."),
                other => format!("You cannot do that to {name}: {other}."),
            }
        );
    }
    if let Some(block) = target.moderation_block(ctx, cache, action)? {
        rda::bail!("I cannot do that to {name}: {block}.");
    }
    Ok(())
}

/// The audit log reason: who did it, and why. Discord keeps up to 512
/// characters.
fn audit_reason(ctx: &Ctx, reason: Option<&str>) -> String {
    let reason = reason.unwrap_or("No reason given");
    format!("{} ({}): {reason}", ctx.user().username, ctx.user_id())
        .chars()
        .take(512)
        .collect()
}

/// Bans a member
#[command(
    guild_only,
    default_permissions = BAN_MEMBERS,
    user_permissions = BAN_MEMBERS,
    bot_permissions = BAN_MEMBERS,
)]
async fn ban(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to ban")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
    #[option(desc = "Delete their messages of the last days", min = 0, max = 7)]
    delete_days: Option<i64>,
) -> Result {
    check_target(&ctx, &cache, &member, ModerationAction::Ban)?;
    let question = format!("Ban {}?", member.display_name());
    if !ctx.confirm(question).yes("Ban").danger().await? {
        ctx.followup("Nobody was banned.").ephemeral().await?;
        return Ok(());
    }
    let delete = days(delete_days.unwrap_or(0).unsigned_abs());
    ctx.guild_id()?
        .ban(&ctx, member.id())
        .delete_messages(delete)
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Banned {}.", member.display_name()))
        .await?;
    Ok(())
}

/// Kicks a member
#[command(
    guild_only,
    default_permissions = KICK_MEMBERS,
    user_permissions = KICK_MEMBERS,
    bot_permissions = KICK_MEMBERS,
)]
async fn kick(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to kick")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    check_target(&ctx, &cache, &member, ModerationAction::Kick)?;
    let question = format!("Kick {}?", member.display_name());
    if !ctx.confirm(question).yes("Kick").danger().await? {
        ctx.followup("Nobody was kicked.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .kick(&ctx, member.id())
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Kicked {}.", member.display_name()))
        .await?;
    Ok(())
}

/// Times a member out
#[command(
    guild_only,
    default_permissions = MODERATE_MEMBERS,
    user_permissions = MODERATE_MEMBERS,
    bot_permissions = MODERATE_MEMBERS,
)]
async fn timeout(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to time out")] member: Member,
    #[option(desc = "For how long, such as 10m, 2h or 1d")] duration: Duration,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    // Discord allows timeouts of up to 28 days.
    rda::ensure!(
        !duration.is_zero() && duration <= days(28),
        "A timeout lasts from one second up to 28 days."
    );
    check_target(&ctx, &cache, &member, ModerationAction::Timeout)?;
    // Shown as "in 2 hours", in each reader's language and kept current.
    let ends = Timestamp::from_wall(ctx.now().to_wall().saturating_add(duration))
        .or_user("That is too far in the future.")?
        .format(TimestampStyle::Relative);
    let question = format!("Time out {}? It ends {ends}.", member.display_name());
    if !ctx.confirm(question).yes("Time out").danger().await? {
        ctx.followup("Nobody was timed out.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .timeout(&ctx, member.id(), duration)
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!(
        "Timed out {}; it ends {ends}.",
        member.display_name()
    ))
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        // The bot cannot act on members whose highest role is at or above
        // its own; the preflight catches that from the cache and answers
        // with a clear message instead of sending a request that fails.
        .preflight()
        .commands((ban, kick, timeout))
        .run()
        .await
}
