# Ready-made commands

You need this page before you write your own help, ping or info command.

`rda::builtins` has commands most bots want. Nothing is registered unless
you add them:

```rust
# /// Rolls a die
# #[command]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
# /// Stores and shows tags
# #[group(subcommands(tag_add))]
# pub struct tag;
# /// Adds a tag
# #[command(name = "add")]
# async fn tag_add(ctx: Ctx) -> Result { Ok(()) }
Client::from_env()?
    .commands((roll, tag, rda::builtins::help(), rda::builtins::ping()))
    .run()
    .await?;
```

- `/help` lists every slash command and subcommand with its description,
  as clickable mentions, in the user's language where your commands have
  translations. It lists what the member can use here: no commands of a
  plugin that is off in the server, none whose permissions they lack, and
  no `guild_only` commands in a DM.
  Long lists have pages of 20 with buttons, and a menu of your categories;
  `/help command:tag add` shows one command with its options. The answer
  is ephemeral.
- `/ping` answers "Pong!" and then shows the gateway heartbeat latency of
  the user's shard and the REST round trip of that answer. In HTTP mode it
  shows only the REST round trip.
- `register` and `servers` are for the bot's owners only, as slash
  commands and, with prefixes set up, as prefix commands (`!register
  guild`). `register` syncs the commands globally, to the current server
  (`register guild`), or removes the server's commands (`register
  clear-guild`). When the server has [commands of its own](server-commands.md),
  both name them first and go on with `confirm` after the target
  (`register guild confirm`). `register clear-global confirm` removes every global
  command, in every server; without `confirm` it only explains what it
  would do. `servers` shows how many servers the bot is in and the
  largest ten.

Discord shows at most 100 characters of a description. Write more with
`#[command(help = "..")]`, or `.help(..)` on a builder: `/help command:roll`
shows it above the options.

Both help commands show commands with a `category`
(`#[command(category = "Moderation")]`, the same key on a group, or
`.category(..)` on a builder) below that heading, after the commands
without one.

For a help command of your own, `ctx.available_commands()` gives the same list,
and `ctx.commands()` every command, for example for a website:

```rust
/// Shows what you can do here
#[command]
async fn menu(ctx: Ctx) -> Result {
    let mut text = String::new();
    for command in ctx.available_commands().await? {
        text.push_str(&format!("{} {}\n", command.mention(), command.description));
    }
    ctx.reply(text).ephemeral().await?;
    Ok(())
}
```

`/help` leaves out commands marked `hidden` (`#[command(hidden)]`,
`#[group(hidden)]`, or `.hidden()` on a builder); `register` and
`servers` are hidden by default, and `.hidden_if(false)` lists them.
Hidden commands are still registered and work for everyone allowed to
use them; hiding only keeps them out of the list. Asked for by name
(`/help command:register`), a hidden command is shown to the bot's
owners and is "no such command" for everyone else.

Commands only the owners may run (`owners_only` on the command or on a
group above it) are shown to the owners only: listed for them, and left
out for everyone else, also when asked for by name. With
`.hidden_if(false)`, `register` and `servers` appear in the owners' list
and stay invisible to everyone else. Your own `Command` implementations
get this from their `permissions()`; a group of your own answers for its
subcommands with `is_owners_only_at`.

Their texts ship in English and German. Your Fluent files can replace
them like RDA's other texts (see [RDA's own texts](translations.md#rdas-own-texts)); the
keys are listed in the `rda::builtins` documentation.
