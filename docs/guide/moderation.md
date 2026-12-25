# Moderation

`GuildIdExt` (in the prelude) bans, kicks, times out, changes roles and
nicknames, with an optional audit log reason. The bot needs the
[permission](how-do-i.md#give-the-bot-a-permission) for each:

```rust
# let (ctx, user, role, users): (Ctx, UserId, RoleId, Vec<UserId>) = any();
let guild = ctx.guild_id()?;
guild.ban(&ctx, user).delete_messages(Duration::from_secs(86_400)).reason("Spam").await?;
guild.unban(&ctx, user).reason("Appeal accepted").await?;
guild.kick(&ctx, user).reason("Asked to leave").await?;
guild.timeout(&ctx, user, Duration::from_secs(600)).await?;
guild.remove_timeout(&ctx, user).await?;
guild.add_role(&ctx, user, role).reason("Verified").await?;
guild.remove_role(&ctx, user, role).await?;
guild.set_nickname(&ctx, user, Some("Klaus")).await?; // None removes it
guild.set_my_nickname(&ctx, Some("Helper")).await?;   // the bot's own
let outcome = guild.bulk_ban(&ctx, users).reason("Raid").await?; // ok / failed
```

`guild.fetch_ban(&ctx, user)` tells whether one user is banned and why, and
`guild.bans(&ctx)` goes through all of them:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
let mut bans = guild.bans(&ctx);
while let Some(ban) = bans.next().await {
    let ban = ban?;
    println!("{}: {}", ban.user.username, ban.reason.as_deref().unwrap_or("no reason"));
}
```

A banned user is no member any more, so the option of an `/unban` command is a
`User`, not a `Member`.

The same trait has `guild.leave(&ctx)`, `guild.fetch_owner(&ctx)` and
`guild.me(&ctx)` (the bot's own member, with its roles and timeout).

A timeout of zero or longer than 28 days, and a nickname of more than
32 characters, is a user error, so a value the user typed can be passed
straight through. With the permission preflight (on unless
`ClientBuilder::preflight(false)`), a bot known to lack the permission,
or to sit below the target in the role hierarchy, gets a
`MissingPermissions` user error and nothing is sent.

A bulk ban or a prune that would remove more than 3 members and more
than 20% of the guild fails with a user error and removes nobody, unless
you add `.confirm()`. Ask the moderator first (a button works well), then
send the confirmed version. This keeps a bug or a mistyped number from
emptying a server.

Pruning removes members who have been inactive for a number of days (1
to 30, 7 by default) and have no roles beyond those you include. Count
first with a dry run; on large guilds, Discord advises not counting the
real prune:

```rust
# let (ctx, guild, member_role): (Ctx, GuildId, RoleId) = any();
let count = guild.prune(&ctx).days(30).include_roles([member_role]).dry_run().await?;
guild.prune(&ctx).days(30).include_roles([member_role]).reason("Inactive").await?;
guild.prune(&ctx).days(30).compute_prune_count(false).await?; // returns None
```

`search_members` finds members whose username or nickname starts with
a name. It returns up to 25 members (Discord alone would return one);
set a limit of up to 1000 for more:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
let members = guild.search_members(&ctx, "alex").limit(25).await?;
```

`audit_log` reads the guild's audit log newest first, a page at a time
as you go, filtered by user, target or action type:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
use rda::model::audit_log::AuditLogActionType;

let mut bans = guild.audit_log(&ctx).action(AuditLogActionType::MemberBanAdd).limit(50);
while let Some(entry) = bans.next().await {
    let entry = entry?;
    // entry.user_id banned entry.target_id, entry.reason says why
}
```

Use `next_page` instead of `next` to get whole pages with the users and
other objects the entries refer to, and `cursor` with `before` to resume
later. To learn who caused an event, see [Find out who did it](audit-log.md).
Days, limits and search names out of range are user errors and
nothing is sent.

## Who may act on whom

Before acting, a moderation command should ask two questions: may the
*bot* do it (otherwise Discord refuses), and may the *moderator* who
used the command (Discord does not check that, so without it a
moderator could use the bot on someone above them). `ModerationExt`, in
the prelude, answers both for any member type from the cache:

```rust
use std::sync::Arc;

use rda::model::format::escape_markdown;

/// Bans a member
#[command(guild_only, default_permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx, cache: Arc<Cache>, target: Member) -> Result {
    // People choose their names: show them as plain text.
    let name = escape_markdown(target.display_name());
    // The moderator: `None`, or the first rule in the way.
    if let Some(block) =
        target.moderation_block_by(&ctx, &cache, ctx.member()?, ModerationAction::Ban)?
    {
        bail!("You can't ban {name}: {block}.");
    }
    // The bot, as a bool.
    ensure!(target.bannable(&ctx, &cache)?, "I can't ban {name}.");
    ctx.guild_id()?.ban(&ctx, target.id()).await?;
    Ok(())
}
```

`bannable`, `kickable`, `moderatable` (timeouts) and `manageable`
(nickname and roles) answer for the bot; `moderation_block` and
`moderation_block_by` return the reason as a `ModerationBlock`, so you
can word your own message:

| `ModerationBlock` | When |
|---|---|
| `TargetIsSelf` | the actor is the target |
| `TargetIsOwner` | the target owns the server; nobody can act on them |
| `MissingPermission(p)` | the actor lacks Ban Members, Kick Members or Timeout Members (Administrator and the owner have all) |
| `TargetIsAdministrator` | a timeout of a member with Administrator; Discord refuses it, even from the owner |
| `RoleHierarchy { target_role, actor_role }` | the target's highest role is not below the actor's |

The highest role is the one with the greatest position; between roles
of the same position the one with the lower ID ranks higher, and two
members whose highest role is the same role do not outrank each other.
The owner outranks everyone; Administrator does not lift anyone above
the hierarchy. `manageable` checks only the owner and the hierarchy;
check `MANAGE_NICKNAMES` or `MANAGE_ROLES` for the change itself.

The answers come from the cache: when it lacks the guild, the bot's
membership or a role, the methods fail with
`ErrorKind::PermissionsUnknown` rather than guess. Passed on with `?`,
that error asks the user to try again in a moment ("The server is not
loaded yet; try again in a moment.", also in German, translatable under
`rda-permissions-unknown`): the cache usually fills within seconds of
the bot connecting. Without a handler
context, `Cache::moderation_by_bot` and `Cache::moderation_by` take the
guild, the members and the time directly.

## More for moderators

- [Auto moderation rules](auto-moderation.md): Discord blocks messages by
  itself.
- [Delete many messages](reading-messages.md) at once.
- [Close a server during a raid](server-tools.md#during-a-raid).
