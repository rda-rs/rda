# Choose the prefix

`PrefixConfig` decides what starts a command:

| Method | Meaning |
|---|---|
| `.prefix("!")`, `.prefixes(["!", "?"])` | Static prefixes. The longest match wins, so `!` and `!!` can coexist |
| `.dynamic(\|message\| ..)` | A function returning more `Prefixes` per message, read from memory. It runs for every message |
| `.guild_config(\|settings: &T\| ..)` | Prefixes from each server's `GuildConfig<T>` settings (needs a store); DMs use the others |
| `.dynamic_async(\|message, ctx\| async { .. })` | An async function returning more `Prefixes`, for prefixes kept elsewhere (a database) |
| `.lookup_timeout(duration)` | How long the two above may take per message (two seconds by default) |
| `.mention(true)` | Mentioning the bot first (`@YourBot roll`). On by default |
| `.case_insensitive(true)` | Whether command names ignore case. On by default |

Without `.prefix(..)` on the builder, prefix commands still answer a
mention of the bot. Discord sends the text of messages that mention the
bot, and of DMs, **even without the Message Content intent**, so the
mention trigger is the one that always works. When you set prefixes but
not the intent, the client logs a warning at start-up.

Messages from bots (your own bot included), webhooks and system messages
never invoke a command.

`.allow_bots([..])` makes an exception for bots and webhooks you run
yourself, such as a deploy script that posts `!announce` through a
webhook. Give it their user or webhook IDs:

```rust
use rda::model::id::WebhookId;

let deploys = WebhookId::new(223704706495545344).unwrap();
let config = PrefixConfig::new().prefix("!").allow_bots([deploys.cast()]);
```

See to it that no answer of one bot is a command of the other, or they
answer each other for ever. A webhook has no roles, so commands that need
permissions refuse it.

## Commands that do not exist

A message that starts with a prefix but names no command is ignored.
`on_unknown` gets it instead, to answer it or to run commands your users
define themselves:

```rust
use rda::interaction::prefix::UnknownCommand;

let config = PrefixConfig::new().prefix("!").on_unknown(
    |unknown: UnknownCommand, ctx: EventCtx| async move {
        if unknown.name == "rules" {
            unknown.message.channel_id.send(&ctx, "Be kind.").await?;
        }
        Ok(())
    },
);
```

Text like `!!!` ends up there too, so answer only names you know
something about.

## A prefix per server

Keep the prefix in the server's settings and let the config read it:

(Run `cargo add serde --features derive` first.)

```rust
use rda::config::{ConfigSection, GuildConfig};
use rda::interaction::prefix::Prefixes;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct PrefixSettings {
    prefix: Option<String>,
}

impl ConfigSection for PrefixSettings {
    const NAME: &'static str = "prefix";
}

/// Sets this server's prefix
#[command(prefix, guild_only, default_permissions = MANAGE_GUILD)]
async fn setprefix(ctx: Ctx, mut stored: GuildConfig<PrefixSettings>, prefix: String) -> Result {
    stored.update(|stored| stored.prefix = Some(prefix.clone())).await?;
    ctx.reply(format!("The prefix is now `{prefix}`.")).await?;
    Ok(())
}

let config = PrefixConfig::new().guild_config(|stored: &PrefixSettings| {
    Prefixes::from(stored.prefix.as_deref().unwrap_or("!"))
});
```

The settings are read for each message in a server, from the store's
cache, so most messages cost no request; a change through
`GuildConfig::update` applies to the next message. With prefixes kept
somewhere else, `dynamic_async` runs your own async function instead;
cache what it reads yourself, since it runs for every message. Either
lookup gets two seconds (`lookup_timeout`): one that fails or takes
longer is logged and the message is matched against the static prefixes
and the mention only, so `@YourBot` keeps working when the store is
down.
