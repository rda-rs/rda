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
gets. `App` has the client builder's methods for registering something; what
belongs to the whole bot, such as its token or cache policy, stays with the
builder:

(`tracing::..` writes to the log and needs `cargo add tracing`.)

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
  and a plugin that needs what the bot does not have (see
  [below](#what-a-plugin-needs)). When two plugins use the same command name,
  custom ID prefix, job, flow or persistent View, the message names both.
- `app.intents(..)` only adds intents: the intents of all plugins and
  the builder are combined.
- Its error handler and middleware apply to its own commands and
  components only. The next section lists what does not.

RDA has one plugin of its own, `ReactionRoles`
([recipe](recipe-reaction-roles.md)). For a server log, welcome messages, a
starboard, giveaways and tickets, `rda new my-bot --template community`
writes the code into your project, where you can change it. Each feature is a
function for `plugin_fn` in a file of its own, so you can also copy a single
one into a bot you have.

### What belongs to the plugin

| Registered with | Applies to |
|---|---|
| `app.on_error(..)`, `app.on_event_failure(..)`, `app.event_middleware(..)`, `app.toggleable(..)`, and `app.middleware(..)` for commands, components, modals, autocomplete and replies | what this plugin and the plugins it adds register, also the Views and flows opened from there |
| `app.middleware(..)` for events | every event of the bot: one that drops an event keeps it from every plugin. `app.event_middleware(..)` is for the plugin's own handlers |
| `app.on(..)` | every event of the bot, also in servers where the plugin is off; `app.on_enabled(..)` skips those |
| `app.state(..)` | the whole bot: there is one value per type, so use types of your own |
| `app.tasks(..)`, `app.jobs(..)` | the whole bot. Two jobs of one name are an error; a task whose name is taken gets the plugin's name in front. `Tasks::on_error` of a plugin's registry is told about that registry's tasks only |
| `app.locales(..)` | the whole bot: put the plugin's name in front of the keys. The bot's own texts win |

### What a plugin needs

Say it in `build`, and a bot without it fails at start-up with a message that
names the plugin, instead of a command failing later:

- `app.requires_store()` for a [store](settings.md#a-store), and
  `app.guild_config::<Welcome>()` for each type of
  [settings](settings.md) it keeps: this also finds two plugins that save
  different settings under one name.
- `app.requires_state::<Database>()` for a value the bot or another plugin
  provides.
- `app.requires_cache("voice states", |policy| policy.voice_states)` for data
  the bot's [cache policy](cache.md) may leave out.
- `app.depends_on::<Economy>()` for another plugin that the bot's author adds.
  `app.ensure(Economy::default())` adds it for them, unless it is there
  already.

### Plugins that work together

A bot of many plugins often has one `/admin` command or one settings menu
that each of them adds to. They do not have to know each other for that:

```rust
# /// Shows how the bot is doing
# #[command]
# async fn status(ctx: Ctx) -> Result { Ok(()) }
# /// Saves the server's settings
# #[command]
# async fn backup(ctx: Ctx) -> Result { Ok(()) }
/// Looks after the bot
#[group(subcommands(status), default_permissions = MANAGE_GUILD)]
struct admin;

/// The pages of the settings menu, one per plugin
#[derive(Default)]
struct SettingsPages(Vec<&'static str>);

struct Backups;

impl Plugin for Backups {
    fn build(self, app: &mut App) -> Result {
        app.extend_group("admin", backup) // /admin backup
            .update_state(|pages: &mut SettingsPages| pages.0.push("Backups"));
        Ok(())
    }
}

// Client::from_env()?.commands(admin).plugin(Backups)
```

The group's permissions, checks and cooldown apply to `/admin backup` too, and
so do the plugin's error handler and switch. The order in which the two are
added does not matter. `update_state` starts with the type's default value; a
command reads the result as `State<SettingsPages>`.
