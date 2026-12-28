//! Cookbook: `/ban`, `/kick` and `/timeout`, each confirmed with buttons
//! first, with the reason in the audit log, visible by default only to
//! members with the matching permission, and refused for members the
//! moderator or the bot does not outrank.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_moderation
//! ```

use rda::helpers::moderation::check_target;
use rda::model::format::{escape_markdown, escape_mentions};
use rda::prelude::*;

/// Someone's name as plain text: people choose it themselves, and in a
/// message of the bot it could look like a link or a mention.
fn plain(name: &str) -> String {
    escape_mentions(&escape_markdown(name))
}

/// The audit log reason: who did it, and why.
fn audit_reason(ctx: &Ctx, reason: Option<&str>) -> String {
    let reason = reason.unwrap_or("No reason given");
    format!("{} ({}): {reason}", ctx.user().username, ctx.user_id())
}

/// Bans someone, also after they left the server
#[command(guild_only, permissions = BAN_MEMBERS)]
async fn ban(
    ctx: Ctx,
    #[option(desc = "Who to ban")] user: UserOrMember,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
    #[option(desc = "Delete their messages of the last days", min = 0, max = 7)]
    delete_days: Option<u8>,
) -> Result {
    // Who is not in the server has no place in the role hierarchy.
    if let Some(member) = &user.member {
        check_target(&ctx, member, ModerationAction::Ban).await?;
    }
    let question = format!("Ban {}?", plain(user.display_name()));
    if !ctx.confirm(question).yes("Ban").danger().await? {
        ctx.followup("Nobody was banned.").ephemeral().await?;
        return Ok(());
    }
    let delete = days(delete_days.unwrap_or(0).into());
    ctx.guild_id()?
        .ban(&ctx, user.id())
        .delete_messages(delete)
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Banned {}.", plain(user.display_name())))
        .await?;
    Ok(())
}

/// Kicks a member
#[command(guild_only, permissions = KICK_MEMBERS)]
async fn kick(
    ctx: Ctx,
    #[option(desc = "Who to kick")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    check_target(&ctx, &member, ModerationAction::Kick).await?;
    let question = format!("Kick {}?", plain(member.display_name()));
    if !ctx.confirm(question).yes("Kick").danger().await? {
        ctx.followup("Nobody was kicked.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .kick(&ctx, member.id())
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Kicked {}.", plain(member.display_name())))
        .await?;
    Ok(())
}

/// Times a member out
#[command(guild_only, permissions = MODERATE_MEMBERS)]
async fn timeout(
    ctx: Ctx,
    #[option(desc = "Who to time out")] member: Member,
    #[option(desc = "For how long, such as 10m, 2h or 1d")] duration: Duration,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    // Discord allows timeouts of up to 28 days.
    rda::ensure!(
        !duration.is_zero() && duration <= days(28),
        "A timeout lasts from one second up to 28 days."
    );
    check_target(&ctx, &member, ModerationAction::Timeout).await?;
    // Shown as "in 2 hours", in each reader's language and kept current.
    let ends = (ctx.now() + duration).relative();
    let question = format!("Time out {}? It ends {ends}.", plain(member.display_name()));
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
        plain(member.display_name())
    ))
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands((ban, kick, timeout))
        .run()
        .await
}
