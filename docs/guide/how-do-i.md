# How do I ...?

Short answers to common questions, with a link to the page that says more.
`ctx` is the context every handler gets.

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

## Members and roles

### Get the user who used a command

`ctx.user_id()` is the ID and `ctx.user()` the user, with
`display_name()` and `display_avatar_url()`.

### Give or remove a role

```rust
# let (ctx, user, role): (Ctx, UserId, RoleId) = any();
let guild = ctx.guild_id()?;
guild.add_role(&ctx, user, role).await?;
guild.remove_role(&ctx, user, role).await?;
```

The bot needs Manage Roles, and its own highest role must be above the
one it gives.

### Check whether the user has a role

```rust
# let (ctx, role): (Ctx, RoleId) = any();
if ctx.member()?.has_role(role) {
    ctx.reply("Welcome back!").await?;
}
```

To limit a whole command, use
[permissions](command-permissions.md) or a [check](checks.md).

### Ban, kick or time out a member

See [Moderation](moderation.md), or start from the
[moderation recipe](recipe-moderation.md).

## The bot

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

## When something does not work

- A new command does not show up: restart Discord, and see
  [how commands reach Discord](command-sync.md).
- An error has a code such as `missing-access`: open the link logged with
  it, or see [Troubleshooting](troubleshooting.md).
- Your question is not here: ask in
  [GitHub Issues](https://github.com/rda-rs/rda/issues).
