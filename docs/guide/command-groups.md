# Groups and context menus

More than one command under a name, and commands in the right-click
menu.

## Groups and subcommands

A group is a unit struct with `#[group]` that lists its subcommands. Only
the group is registered:

```rust
/// Stores, shows and removes tags
#[group(subcommands(tag_add, tag_show), guild_only)]
pub struct tag;

/// Adds a tag
#[command(name = "add")]
async fn tag_add(ctx: Ctx, #[option(desc = "The tag's name")] name: String) -> Result {
    ctx.reply(format!("Added `{name}`.")).await?;
    Ok(())
}

/// Shows a tag
#[command(name = "show")]
async fn tag_show(ctx: Ctx, #[option(desc = "The tag's name")] name: String) -> Result {
    ctx.reply(format!("This is `{name}`.")).await?;
    Ok(())
}

// Client::from_env()?.commands(tag)  ->  /tag add, /tag show
```

Groups can nest one level (`/tag config reset`: a `#[group(name =
"config", ..)]` inside the top group), which is as deep as Discord allows.
Settings that only a top-level command can have (`guild_only`, `nsfw`,
`default_permissions`, `contexts` and `install`) go on the top group: a
subcommand or nested group that sets one does not compile, and a
`GroupBuilder` subcommand with one makes `build()` of the client fail.
Checks, cooldowns, `defer` and `ephemeral` on a group apply to all its
subcommands. See the
[`groups_tags`](../../examples/examples/groups_tags.rs) example.

## Context menus

A context menu command appears in the **Apps** menu of a user or message.
It takes no options; name it with `user_menu = ".."` or `message_menu = ".."`.
The name may contain spaces and capitals.

Take the user or message the menu was opened on as a `Target<User>` or
`Target<Message>` parameter; it derefs to the value, and Discord sends it
with the interaction, so no request is made. In a server,
`Target<Member>` has the roles and the nickname too, and
`Option<Target<Member>>` is `None` for someone who left:

```rust
#[command(user_menu = "Account age")]
async fn account_age(ctx: Ctx, target: Target<User>) -> Result {
    // An ID holds the time it was made.
    let since = target.id.created_at().relative();
    ctx.reply(format!("{} joined Discord {since}.", target.username)).await?;
    Ok(())
}

#[command(message_menu = "Count words")]
async fn count_words(ctx: Ctx, target: Target<Message>) -> Result {
    let words = target.content.split_whitespace().count();
    ctx.reply(format!("That message has {words} words.")).await?;
    Ok(())
}
```

To offer the same thing as a slash command, let one call the other: the function
of a command `profile` is `profile::run`.

```rust
/// Shows somebody's profile
#[command]
async fn profile(ctx: Ctx, user: User) -> Result {
    ctx.reply(format!("This is {}.", user.username)).await?;
    Ok(())
}

#[command(user_menu = "Profile")]
async fn profile_menu(ctx: Ctx, target: Target<User>) -> Result {
    profile::run(ctx, target.0).await
}
```

Register them with `.commands(..)` like slash commands. The text of a
message target is included even without the Message Content intent. See
the [`context_menu`](../../examples/examples/context_menu.rs) example.

## Mentioning commands

A command mention (`</roll:123>`) shows as a link that fills in the command
when clicked. It needs the ID Discord gave the command, which the client
learns when it syncs the commands at start-up:

```rust
# let ctx: Ctx = any();
# /// Rolls a die
# #[command]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
# /// Stores and shows tags
# #[group(subcommands(tag_add))]
# pub struct tag;
# /// Adds a tag
# #[command(name = "add")]
# async fn tag_add(ctx: Ctx) -> Result { Ok(()) }
ctx.reply(format!("Try {}!", ctx.mention_command(roll)?)).await?;
ctx.reply(format!("Add one with {}.", ctx.mention_subcommand(tag, "add")?)).await?;
```

Only slash commands can be mentioned. An HTTP bot does not sync: give it the
IDs with `CommandIds::from_commands`. In a debug build with a development
guild the IDs are those of the guild's commands, so the links work in that
guild. Outside handlers, use `client.command_ids()`.

## Entry point (Activities)

An app with an [Activity](https://discord.com/developers/docs/activities/overview)
has one entry point command: the command that opens the Activity from the
App Launcher. Mark it with `entry_point`; it takes no options and needs a
description. Its handler usually launches the Activity:

```rust
/// Open the game
#[command(entry_point, name = "Launch")]
async fn launch(ctx: Ctx) -> Result {
    ctx.launch_activity().await?;
    Ok(())
}
```

`ctx.launch_activity_instance()` does the same and returns the ID of the
Activity instance, the key for what the people in it share.

Discord accepts the entry point command only as a global command, so it is
not synced to a development guild. If your app keeps an entry point command
that the bot does not define, for example the one Discord creates when
Activities are turned on, command sync leaves it in place.
