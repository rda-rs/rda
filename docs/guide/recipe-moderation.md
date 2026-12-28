# Moderation commands

`/ban`, `/kick` and `/timeout` ask the moderator to confirm with buttons,
write who did it and why into the audit log, are shown by default only to
members with the matching permission, and refuse members the moderator
does not outrank.

**Needs:** no intents. The bot needs **Ban Members**, **Kick Members** and
**Timeout Members** (for timeouts), and its highest role must be above the
target's highest role: see
[Give the bot a permission](how-do-i.md#give-the-bot-a-permission).

<!-- file: examples/examples/cookbook_moderation.rs -->
```rust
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
  `check_target` asks for both and tells the moderator what stands in the
  way. See
  [Who may act on whom](moderation.md#who-may-act-on-whom). The
  permission preflight (on by default) checks the bot's side again from
  the cache before each request.
- Nobody can time out a member with the Administrator permission or the
  server owner; Discord refuses. A timeout lasts at most 28 days.
- `ctx.confirm` answers "no" when nobody clicks within a minute. Its
  question is ephemeral; the result is posted with `ctx.followup`, which
  everyone in the channel sees.
- RDA cuts audit log reasons to Discord's 512 characters. A ban can delete
  up to 7 days of the member's messages.
- `/ban` takes a `UserOrMember`: a member, or any other user by their ID,
  such as a spammer who already left. A `Member` option, as in `/kick` and
  `/timeout`, only accepts members of the server.
