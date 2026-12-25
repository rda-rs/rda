# Commands a server makes itself

Some bots let each server add commands: `/rules` with the server's own text.
These are not in your code. The bot creates them while it runs, and one handler
answers all of them.

```rust
use rda::prelude::*;
use rda::model::command::CommandSpec;

/// Adds a command to this server
#[command(guild_only, user_permissions = MANAGE_GUILD)]
async fn add(ctx: Ctx, name: String, text: String) -> Result {
    let commands = ctx.guild_commands().await?;
    commands.set(&CommandSpec::slash(&name, "A command of this server")).await?;
    save(&name, &text); // in your database, for this server
    ctx.reply(format!("`/{name}` is ready.")).await?;
    Ok(())
}

/// Gets every command that has no handler of its own
async fn custom(ctx: Ctx) -> Result {
    let name = ctx.command_name().unwrap_or_default();
    ctx.reply(text_of(name)).await?; // from your database
    Ok(())
}

# fn save(name: &str, text: &str) {}
# fn text_of(name: &str) -> String { String::new() }
#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(add)
        .unknown_command(custom)
        .run()
        .await
}
```

- `set` creates the command, or replaces the one with that name. Members see it
  at once.
- `remove(CommandKind::Slash, "rules")` deletes it, `list()` shows what the
  server has, and `replace(&[..])` makes the list exactly yours.
- Options work too: add them to the `CommandSpec` and read them with
  `ctx.option::<String>("who")?`. For suggestions while the user types, add
  `.unknown_autocomplete(..)` beside `.unknown_command(..)`.
- `set` refuses a name your bot already uses, and the user is told to choose
  another one.
- Discord allows 100 slash commands per server and 200 new ones per day.

## Commands for your own server

Staff commands belong in your code, but only your team should see them. Give
them to `guild_commands` with the servers they are for:

```rust
# /// Shows how the bot is doing
# #[command]
# async fn status(ctx: Ctx) -> Result { Ok(()) }
# fn setup(client: rda::client::ClientBuilder) -> rda::client::ClientBuilder {
const SUPPORT: GuildId = GuildId::new(197038439483310086).unwrap();

client.guild_commands([SUPPORT], status)
# }
```

They work like all others: with options, checks, prefixes and help. The bot
registers them there when it starts and removes the ones you deleted from the
code. A bot with an `unknown_command` handler removes none: they may have been
made at run time.

## In your test server

Do not add commands at run time in your `dev_guild`: there the bot syncs its
own commands at every start and removes the others. Use a second test server. The owner
command `register guild` would remove them too, so it asks first.
