# Plugins and ready-made commands

## Ready-made commands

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

## Plugins

A plugin packages a feature (its commands, components, event handlers,
middleware, state and intents) as one value you add with `.plugin(..)`.
Implement `Plugin` and register everything on the `App` that `build`
gets; `App` has the same registration methods as the client builder:

```rust
# /// Shows your rank
# #[command]
# async fn rank(ctx: Ctx) -> Result { Ok(()) }
# /// Shows the leaderboard
# #[command]
# async fn leaderboard(ctx: Ctx) -> Result { Ok(()) }
pub struct Leveling {
    pub xp_per_message: u32,
}

impl Plugin for Leveling {
    fn build(self, app: &mut App) -> Result {
        app.state(self)
            .commands((rank, leaderboard))
            .on(async |_: Ready| {
                tracing::info!("leveling ready");
                Ok(())
            });
        Ok(())
    }
}

// Client::from_env()?.plugin(Leveling { xp_per_message: 5 })
```

A closure is a plugin too, added with `plugin_fn`:
`.plugin_fn(|app: &mut App| { app.commands(ping); Ok(()) })`.

- A plugin's `build` runs when it is added, so plugins set up in the
  order they are added. Lifecycle work goes into ordinary event
  handlers, such as one for `Ready`.
- `build()` on the client reports a plugin whose `build` returned an
  error, two plugins with the same `name()` (the type's path by default),
  and a plugin that called `app.depends_on::<Other>()` without `Other`
  being added.
- `app.intents(..)` only adds intents: the intents of all plugins and
  the builder are combined.
- Middleware a plugin adds runs around every call of its point, not only
  around the plugin's own commands.

RDA has one plugin of its own, `ReactionRoles`
([recipe](recipe-reaction-roles.md)). For a server log, welcome messages, a
starboard, giveaways and tickets, `rda new my-bot --template community`
writes the code into your project, where you can change it. Each feature is a
function for `plugin_fn` in a file of its own, so you can also copy a single
one into a bot you have.

A plugin that keeps data calls `app.requires_store()` in its `build`. A
client without a [store](settings.md#a-store) then fails at start-up and
names the plugin.
