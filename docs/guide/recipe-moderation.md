# Moderation commands

`/ban`, `/kick` and `/timeout` ask the moderator to confirm with buttons,
write who did it and why into the audit log, are shown by default only to
members with the matching permission, and refuse members the moderator
does not outrank.

**Needs:** no intents. The bot needs **Ban Members**, **Kick Members** and
**Moderate Members** (for timeouts), and its highest role must be above the
target's highest role.

<!-- file: examples/examples/cookbook_moderation.rs -->
```rust
//! Cookbook: `/ban`, `/kick` and `/timeout`, each confirmed with buttons
//! first, with the reason in the audit log, visible by default only to
//! members with the matching permission, and refused for members the
//! moderator or the bot does not outrank.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_moderation
//! ```

use std::sync::Arc;

use rda::model::format::{escape_markdown, escape_mentions};
use rda::prelude::*;

/// The member's name as plain text: people choose it themselves, and in a
/// message of the bot it could look like a link or a mention.
fn name(member: &Member) -> String {
    escape_mentions(&escape_markdown(member.display_name()))
}

/// Fails with a message for the moderator unless both they and the bot
/// may do `action` to `target`: nobody acts on themselves or on the
/// owner, and only on members below their own highest role. Discord
/// checks the bot's rank itself, but not the moderator's.
fn check_target(ctx: &Ctx, cache: &Cache, target: &Member, action: ModerationAction) -> Result {
    let name = name(target);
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
#[command(guild_only, permissions = BAN_MEMBERS)]
async fn ban(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to ban")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
    #[option(desc = "Delete their messages of the last days", min = 0, max = 7)]
    delete_days: Option<i64>,
) -> Result {
    check_target(&ctx, &cache, &member, ModerationAction::Ban)?;
    let question = format!("Ban {}?", name(&member));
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
    ctx.followup(format!("Banned {}.", name(&member))).await?;
    Ok(())
}

/// Kicks a member
#[command(guild_only, permissions = KICK_MEMBERS)]
async fn kick(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to kick")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    check_target(&ctx, &cache, &member, ModerationAction::Kick)?;
    let question = format!("Kick {}?", name(&member));
    if !ctx.confirm(question).yes("Kick").danger().await? {
        ctx.followup("Nobody was kicked.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .kick(&ctx, member.id())
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Kicked {}.", name(&member))).await?;
    Ok(())
}

/// Times a member out
#[command(guild_only, permissions = MODERATE_MEMBERS)]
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
    let ends = (ctx.now() + duration).relative();
    let question = format!("Time out {}? It ends {ends}.", name(&member));
    if !ctx.confirm(question).yes("Time out").danger().await? {
        ctx.followup("Nobody was timed out.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .timeout(&ctx, member.id(), duration)
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Timed out {}; it ends {ends}.", name(&member)))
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
```

Notes:

- `permissions = BAN_MEMBERS` sets three things at once. As
  `default_permissions` it only hides a command; server admins can show
  it to anyone. As `user_permissions` it is the real check: it runs on
  every use, from the permissions Discord sends with the interaction. As
  `bot_permissions` it checks the bot's own permissions in the channel.
  See [Required permissions](command-permissions.md#required-permissions).
- Discord enforces the role hierarchy for the **bot** only: it cannot ban,
  kick or time out members whose highest role is at or above its own. For
  the **moderator**, Discord checks nothing (the bot does the work), so
  `check_target` asks both: `moderation_block_by` for the moderator and
  `moderation_block` for the bot (`ModerationExt`, in the prelude). Each
  returns the first rule in the way as a `ModerationBlock` (the target is
  the actor or the owner, a missing permission, an Administrator who
  cannot be timed out, or the role hierarchy), ordering roles as Discord
  does (by position, then the lower ID first among equal positions) and
  letting the owner outrank everyone. See
  [Who may act on whom](moderation.md#who-may-act-on-whom). The
  permission preflight (on by default) checks the bot's side again from
  the cache before each request.
- Nobody can time out a member with the Administrator permission or the
  server owner; Discord refuses. A timeout lasts at most 28 days.
- `ctx.confirm` answers "no" when nobody clicks within a minute. Its
  question is ephemeral; the result is posted with `ctx.followup`, which
  everyone in the channel sees.
- Audit log reasons are cut to Discord's 512 characters. A ban can delete
  up to 7 days of the member's messages.
- `Member` options only accept members of the server. To ban someone who
  already left, take a `UserId` option and skip the role check.
