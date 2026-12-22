# What the bot may do

RDA checks many requests against the bot's permissions before it sends
them, so a missing permission is named instead of answered with a 403.

Discord refuses a request the bot has no permission for, and too many
refused requests count against the bot's limit on invalid requests. RDA
gives you three ways to check first.

**The command's own requirements.** `bot_permissions` and
`user_permissions` on `#[command]` are checked from the interaction
before the handler runs; see
[Required permissions](command-permissions.md#required-permissions).
`ctx.app_permissions()` and `ctx.user_permissions()` read the same
values from the interaction for the channel it was used in.

**Anyone's permissions in any channel.** `Resolver::permissions_in`
computes a member's permissions in a channel, with roles, channel
overwrites, timeouts and a thread's parent taken into account. The
pieces come from the cache when it has them, else from Discord:

```rust
/// Tells whether a member can read a channel
#[command(guild_only)]
async fn can_read(ctx: Ctx, member: UserId, channel: ChannelId) -> Result {
    let permissions = ctx.permissions_in(member, channel).await?; // this guild
    let can = permissions.contains(Permissions::VIEW_CHANNEL);
    ctx.reply(format!("{}: {can}", member.mention())).ephemeral().await?;
    Ok(())
}

// Elsewhere, with the guild given:
# let (ctx, guild, user, channel): (Ctx, GuildId, UserId, ChannelId) = any();
let permissions = ctx.resolve().permissions_in(guild, user, channel).await?;
```

**The permission preflight.** RDA's helpers (sending,
deleting, pinning, reacting, creating threads and posts, moderation, ...)
check against the cache before each request when they are called through
a handler context. It is on by default; turn it off on the client
builder to send every request and let Discord decide:

```rust
Client::from_env()?
    .preflight(false)
```

- When the bot is known to lack a permission, nothing is sent and the
  helper fails with a `MissingPermissions` user error that says what is
  missing, such as `Pin Messages missing in <#123>`. A command's error
  handler shows it to the user like any user error.
- When the cache cannot tell (the data is missing, the channel is hidden
  from the bot), the request is sent and Discord decides.
- The preflight never grants anything and only checks the bot. Never use
  it to decide what a *user* may do; that is what `user_permissions`
  and `permissions_in` are for.
- It needs the cache, and calls made with the bare `Http` client skip
  it. `rda::helpers::preflight::Preflighter` runs the same checks from
  code of your own.
