# Who can use a command

| Key | Effect |
|---|---|
| `guild_only` | Only in servers, not in DMs |
| `contexts = [guild, bot_dm, private_channel]` | Where it can be used |
| `install = [guild, user]` | Which installations show it: see [Commands users take with them](user-install.md) |
| `default_permissions = BAN_MEMBERS \| KICK_MEMBERS` | Who sees it by default; server admins can change this |
| `permissions = BAN_MEMBERS` | `default_permissions`, `user_permissions` and `bot_permissions` at once (see [Required permissions](#required-permissions)) |
| `admins_only` | Only administrators by default |
| `nsfw` | Only in age-restricted channels |

`contexts` and `install` apply to global commands only; commands synced to
a guild (such as the development guild of a debug build) are sent without
them. Without `install`, a new command gets the installation types the
application is configured for, and the sync leaves those of a registered
command as they are; write `install = [..]` to change them.

```rust
/// Bans a member
#[command(guild_only, default_permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx, #[option(desc = "Who to ban")] member: UserId) -> Result {
    rda::ensure!(member != ctx.user_id(), "You cannot ban yourself.");
    ctx.reply(format!("Would ban {}.", member.mention())).await?;
    Ok(())
}
```

`default_permissions` hides the command; it is not a security check on its
own, because server admins can override it. Use `user_permissions` when it
matters (see below).

## Required permissions

`user_permissions` and `bot_permissions` are checked every time the
command is used, before its checks, cooldown and concurrency limit:

```rust
/// Bans a member
#[command(
    guild_only,
    default_permissions = BAN_MEMBERS,  // who sees it by default
    user_permissions = BAN_MEMBERS,     // who may use it
    bot_permissions = BAN_MEMBERS,      // what the bot needs in the channel
)]
async fn ban(ctx: Ctx, member: UserId) -> Result {
    ctx.reply(format!("Would ban {}.", member.mention())).await?;
    Ok(())
}
```

When the bot does itself what the member asks for, all three sides need the
same permission, and `permissions = ..` sets them together. (A command that
only changes your bot's own data needs the first two.) This is the same
command:

```rust
/// Bans a member
#[command(guild_only, permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx, member: UserId) -> Result {
    ctx.reply(format!("Would ban {}.", member.mention())).await?;
    Ok(())
}
```

A separate key wins over the shorthand for its side, so
`permissions = MANAGE_ROLES, bot_permissions = MANAGE_ROLES | EMBED_LINKS`
asks more of the bot only. Like `default_permissions`, `permissions` goes
on a top-level command or group, not on a subcommand. The builder
equivalent is `.permissions(Permissions::BAN_MEMBERS)` on `CommandBuilder`
and `GroupBuilder`.

| Key | Checked against | When it fails |
|---|---|---|
| `user_permissions` | the member's permissions in the channel, from the interaction | "You need the Ban Members permission to use this command." |
| `bot_permissions` | the bot's permissions in the channel, from the interaction | "I need the Manage Roles, Pin Messages permissions here to do that." |

- Both come from the interaction itself, so no cache is needed, and
  channel overwrites are already applied.
- Outside a server (DMs, group DMs) there are no server permissions, so
  `user_permissions` is skipped there. Combine it with `guild_only` for
  commands that only make sense in a server.
- A member with Administrator passes every requirement.
- The user is checked first; the handler does not run when either check
  fails. The error is a user error of kind `MissingPermissions`, so an
  `on_error` handler can tell it apart.
- On a `#[group]` the keys apply to every subcommand, and a subcommand's
  own keys add to the group's.
- These requirements are not sent to Discord; they are the framework's own
  checks. The builder has the same: `.user_permissions(..)` and
  `.bot_permissions(..)` on `CommandBuilder` and `GroupBuilder`.

The bot's invite link can ask for exactly what the commands declare:

```rust
# let application_id: rda::model::id::ApplicationId = any();
# /// Bans a member
# #[command]
# async fn ban(ctx: Ctx) -> Result { Ok(()) }
# /// Deletes messages
# #[command]
# async fn purge(ctx: Ctx) -> Result { Ok(()) }
# /// Manages tags
# #[command]
# async fn tag(ctx: Ctx) -> Result { Ok(()) }
use rda::http::oauth::AuthorizationUrl;

let commands = (ban, purge, tag);
let invite = AuthorizationUrl::bot(application_id)
    .permissions(Permissions::from_commands(&commands))
    .build()?;
// ...and register the same set: `.commands(commands)`.
```

`Permissions::from_commands` (in the prelude) is the union of the
commands' `bot_permissions`, subcommands included. Permissions a handler
needs but does not declare are not in it, so declare them.

## Where it was used

Besides the options, every interaction says where it came from and what
the app may do there. `ctx.details()` (or `interaction.details()`) has
them typed:

| Field | What it is |
|---|---|
| `locale`, `guild_locale` | The user's and the server's language (`ctx.locale()`, `ctx.guild_locale()`) |
| `app_permissions` | The bot's permissions in that channel, overwrites applied (`ctx.app_permissions()`) |
| `context` | `Guild`, `BotDm` or `PrivateChannel` |
| `authorizing_integration_owners` | The server install (`guild_id`) and the user install (`user_install`) that authorized it |
| `attachment_size_limit` | The largest file a reply may attach, in bytes |

```rust
/// Posts the rules and pins them
#[command(guild_only)]
async fn rules(ctx: Ctx) -> Result {
    let allowed = ctx
        .app_permissions()
        .is_some_and(|granted| granted.contains(Permissions::PIN_MESSAGES));
    rda::ensure!(allowed, "I may not pin messages here.");
    let message = ctx.channel_id().send(&ctx, "Be kind.").await?;
    message.pin(&ctx).await?;
    ctx.reply("Posted and pinned.").ephemeral().await?;
    Ok(())
}
```

A field Discord sends in a shape RDA does not expect is `None` and never
stops the command. `interaction.entitlements()` has the entitlements, and
the raw `interaction.payload` keeps everything as sent.

### Apps that only the user installed

With `install = [user]`, people can use a command in servers where the bot
is not a member. There the bot can only answer: `ctx.reply(..)` works, but
`ctx.channel_id().send(..)` and other requests for the server fail, and
nothing about the server is in the cache. Discord also allows only five
followups per interaction and refuses the next one with the code
`MAX_FOLLOWUPS`. Edit an answer instead of sending many:

```rust
# let ctx: Ctx = any();
let alone = ctx
    .details()
    .is_some_and(|details| details.authorizing_integration_owners.is_user_install_only());
if alone {
    ctx.reply("Here are the first results.").await?;
}
```

## Owner-only commands

`#[command(owners_only)]` (or `.owners_only()` on a builder) limits a
command to the people who own the bot: the owner of its team in the
Developer Portal and the accepted members with the admin or developer
role (read-only members are not owners), or its owner. The client reads
them when it
starts; `ClientBuilder::owners([..])` sets the list yourself. An
[HTTP bot](http-interactions.md) does not read them: name them with
`HttpBotBuilder::owners([..])`, or the command refuses everyone. Everyone
else gets "Only the bot's owners can use this." Hide such commands from
others too, with `default_permissions = ADMINISTRATOR`.

With `owners_skip_permissions(true)` on the builder, owners also pass
`user_permissions`, in every server. They then act there through the bot
without the admins knowing, so leave it off unless you need it.

## Premium commands

`#[command(requires_sku = PRO)]` (or `.requires_sku(PRO)`), where `PRO` is
a `SkuId` constant from your app's monetization settings, limits a command
to users (or servers) entitled to that SKU. Discord sends the entitlements
with every interaction, so no request is made. Others get "This is a
premium feature." with a button that opens the purchase screen for the
SKU. `rda::interaction::command::has_entitlement` runs the same check on
any payload, for handlers that offer a premium extra inside a free
command.
