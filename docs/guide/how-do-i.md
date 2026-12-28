# How do I ...?

Short answers to common questions, with a link to the page that says more.
`ctx` is the context every handler gets. Code that starts with a dot goes
into `main`, between `Client::from_env()?` and `.run()`.

## Messages

### Send a message to a channel

```rust
# let ctx: Ctx = any();
let channel = ChannelId::new(123456789012345678).unwrap();
channel.send(&ctx, "Hello!").await?;
```

More: [Send messages](messages.md).

### Send a direct message

```rust
# let (ctx, user): (Ctx, UserId) = any();
user.send(&ctx, "Your report was received.").await?;
```

This fails when the user's DMs are closed:
[what to do then](messages.md#sending-to-a-channel-or-a-user).

### Answer so that only the user sees it

```rust
# let ctx: Ctx = any();
ctx.reply("Saved.").ephemeral().await?;
```

### Delete an answer after a few seconds

```rust
# let ctx: Ctx = any();
ctx.reply("Saved.").delete_after(secs(5)).await?;
```

### Edit or delete a message of the bot

```rust
# let (ctx, channel): (Ctx, ChannelId) = any();
let sent = channel.send(&ctx, "Counting votes...").await?;
sent.edit(&ctx, "The vote has ended.").await?;
sent.delete(&ctx).await?;
```

`sent.id` is its ID; keep that to [edit it later](reading-messages.md).
`ctx.reply(..)` gives a [handle](replying.md) with the same methods.

### Delete many messages

```rust
# let ctx: Ctx = any();
let deleted = ctx.channel_id().purge(&ctx, 50).await?;
```

More: [Deleting messages](reading-messages.md).

### Send a picture or another file

```rust
# let ctx: Ctx = any();
ctx.reply(Reply::new().file(Upload::path("cat.png")?)).await?;
```

More: [Files](embeds-and-files.md#files).

### React to a message

```rust
# let (ctx, message): (Ctx, Message) = any();
message.react(&ctx, "👍").await?;
```

More: [Reactions](threads-and-webhooks.md#reactions).

### Mention someone

`user.mention()` writes the mention. In a message it pings nobody until
you allow it: [Mentions and pings](formatting.md#mentions-and-pings).

### Show a time in everyone's own time zone

```rust
# let (ctx, starts_at): (Ctx, Timestamp) = any();
ctx.reply(format!("We start {}.", starts_at.relative())).await?;
```

### Ask the user something

A [form](forms.md) for text, [yes or no](prompts.md) with two buttons, or
[wait for a message](waiting.md#waiting-for-an-answer).

### Turn buttons off after a while

See [When the time is over](views.md#when-the-time-is-over).

### Read what people write

Handle `MessageCreate`, and turn on the Message Content intent twice: in
the Developer Portal, and in your code. Without both, the text is empty.

```rust
# Client::from_env()?
.on(async |message: MessageCreate| {
    println!("{}", message.content);
    Ok(())
})
.intents(Intents::MESSAGE_CONTENT)
```

More: [Intents](intents.md). A [command](commands.md) needs neither.

### Use data from a website, or a file from a link

See [Call a web API](web-requests.md).

### Let a website control the bot

See [Use the bot from your website](own-website.md).

### Pick a random number

Add the `rand` crate with `cargo add rand`:

```rust
let rolled = rand::random_range(1..=6);
```

### Use an emoji of your own

See [Emojis](formatting.md#emojis).

## Members, roles and channels

### Get the user who used a command

`ctx.user_id()` is the ID and `ctx.user()` the user, with
`display_name()` and `display_avatar_url()`. A `Member` (`ctx.member()?`) is a
user in one server, with a nickname and roles.

### Give or remove a role

```rust
# let (ctx, user, role): (Ctx, UserId, RoleId) = any();
let guild = ctx.guild_id()?;
guild.add_role(&ctx, user, role).await?;
guild.remove_role(&ctx, user, role).await?;
```

The bot needs [Manage Roles](#give-the-bot-a-permission), and its own highest
role must be above the one it gives.

### Create a channel or a role

See [Create channels and roles](channels-and-roles.md).

### Notice when a member gets or loses a role

Handle `GuildMemberUpdate` and keep members in the cache:
[What it was before](events.md#what-it-was-before).

### Find a channel or role by its name

See [Use the cache](cache.md).

### Check whether the user has a role

```rust
# let (ctx, role): (Ctx, RoleId) = any();
if ctx.member()?.has_role(role) {
    ctx.reply("Welcome back!").await?;
}
```

To limit a whole command, use
[permissions](command-permissions.md) or a [check](checks.md). For commands
only you may use, write `#[command(owners_only)]`.

### Block a user from the bot

See [Run code around every command](middleware.md).

### Ban, unban, kick or time out a member

See [Moderation](moderation.md), or start from the
[moderation recipe](recipe-moderation.md).

### List everyone with a role

See [Every member of a server](cache.md#every-member-of-a-server).

## The bot

### Give the bot a permission

In Discord, open Server Settings › Roles, choose the role with your bot's name
and switch the permission on. To ban, kick or give roles, also drag that role
above the roles it should manage. A channel can still take a permission away
in its own settings.

For new servers, put the permissions into the invite link. The
[`rda` tool](cli.md) prints one:

```sh
rda invite --permissions "Ban Members, Manage Roles"
```

### Know when the bot joins or leaves a server

Handle `GuildJoined`: it comes only when the bot was just added. Do not use
`GuildCreate` for that, since it comes for **every** server each time the bot
starts. When the bot leaves:

```rust
# Client::from_env()?
.on(async |left: GuildLeft| {
    println!("The bot left {}", left.guild_id);
    Ok(())
})
```

Do not use `GuildDelete` for that, since it also comes when Discord has an
outage and the server comes back.

`cache.guild_count()` is the number of servers of this process. Discord knows
the total of a bot in several processes, roughly:

```rust
# let ctx: Ctx = any();
let application = ctx.http().api().get_my_application().await?;
println!("{:?} servers", application.approximate_guild_count);
```

### Set the bot's status

```rust
# Client::from_env()?
.presence(BotPresence::online().activity(BotActivity::listening("/help")))
```

Change it later with `ctx.set_presence(..)`. The bot's name and picture
change with [`edit_profile`](guild-features.md#server-settings-and-the-bots-profile).

### Answer when the work takes longer than three seconds

Do the work and reply when it is done. RDA tells Discord in time that the
answer comes later: [Reply to a command](replying.md).

### Wait a few seconds, or do heavy work

See [Slow code and waiting](troubleshooting.md#slow-code-and-waiting).

### Show how fast the bot answers

Add the ready-made `/ping`: [Ready-made commands](ready-made-commands.md).

### Play sounds or music

See [Voice](voice.md) for files and radio, and [Lavalink](music.md) for songs
by search.

### Remove a command

Delete it from `.commands(..)`. The bot removes it from Discord at the next
start: [How commands reach Discord](command-sync.md).

### Share a database or settings with every handler

```rust
struct Settings {
    greeting: String,
}

/// Greets you
#[command]
async fn greet(ctx: Ctx, settings: State<Settings>) -> Result {
    ctx.reply(settings.greeting.as_str()).await?;
    Ok(())
}
```

Pass the value to the client once, with `.state(settings)`. More:
[Shared state](commands.md#shared-state), [Use a database](database.md).

### Do something every day

Write a [task](tasks.md). For something that happens once, later, use a
[job](jobs.md).

### Keep the bot running

See [Put it online](put-online.md).

### Does my bot need sharding?

You do not have to set anything. RDA asks Discord how many shards the bot
should have, runs them in one process and adds more while the bot grows.
"Large bots" in the menu is for bots that one computer cannot carry.

## When something does not work

- A new command does not show up: restart Discord, and see
  [how commands reach Discord](command-sync.md).
- An error has a code such as `missing-access`: open the link logged with
  it, or see [Troubleshooting](troubleshooting.md).
- Your question is not here: ask in
  [GitHub Issues](https://github.com/rda-rs/rda/issues).
