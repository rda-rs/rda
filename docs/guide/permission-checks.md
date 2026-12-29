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

Without a channel, `cache.permissions(guild, &member, now)` says what
someone may do in the whole server, and `cache.bot_permissions(guild, now)`
what the bot may.

**A role that someone chose.** When staff choose the role for a role menu or
for new members, the bot gives it later, and Discord checks only the bot.
Check the person too, or everyone who may change the bot's settings can give
themselves any role below the bot's:

```rust
use rda::helpers::roles::check_role_choice;

/// Chooses the role new members get
#[command(guild_only, default_permissions = MANAGE_GUILD)]
async fn welcome_role(ctx: Ctx, role: RoleId) -> Result {
    check_role_choice(&ctx, role).await?; // tells the member what is wrong
    // ... save it ...
    ctx.reply(format!("New members get {}.", role.mention())).await?;
    Ok(())
}
```

`ctx.resolve().role_block_for_bot(..)` and `role_block_for(..)` give the reason
as a value instead; `cache` has both without `.await`.

**A channel that someone chose.** The same goes for the channel of a log or a
welcome message: `check_channel_choice(&ctx, channel, needed).await?` from
`rda::helpers::channels` refuses one where the bot or the member lacks a
permission in `needed`, such as `Permissions::SEND_MESSAGES`.

**Copying a message to another channel.** A starboard, a log or a quote must
not show what its readers could not see where it was written:

```rust
# let (cache, guild): (std::sync::Arc<rda::cache::Cache>, GuildId) = any();
# let (from, to): (ChannelId, ChannelId) = any();
let may_show = cache.said_in(guild, from).may_show_in(to).unwrap_or(false);
```

It is `true` when everyone who sees `to` sees `from` too, and an error when the
cache does not know.

**The permission preflight.** RDA's helpers (sending,
deleting, pinning, reacting, creating threads and posts, moderation, ...)
check against the cache before each request when they are called through
a handler context. It is on by default; turn it off on the client
builder to send every request and let Discord decide:

```rust
Client::from_env()?
    .without_preflight()
```

- When the bot is known to lack a permission, nothing is sent and the
  helper fails with a `MissingPermissions` user error that says what is
  missing, such as `Pin Messages missing in <#123>`. A command's error
  handler shows it to the user like any user error.
- When the cache cannot tell (the data is missing, the channel is hidden
  from the bot), the request is sent and Discord decides.
- For five seconds after the bot changed roles or overwrites itself, a
  request is sent even when the cache says no: the cache hears of the
  change only when Discord's event arrives.
- The preflight never grants anything and only checks the bot. Never use
  it to decide what a *user* may do; that is what `user_permissions`
  and `permissions_in` are for.
- It needs the cache, and calls made with the bare `Http` client skip
  it. `rda::helpers::preflight::Preflighter` runs the same checks from
  code of your own.
