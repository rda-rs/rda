# Per-guild settings

Most bots let each server change a few things: a welcome text, a log
channel, which features are on. RDA keeps such settings in a **store**
and hands them to commands as a typed parameter.

## A store

A store is where the bot keeps data that must outlive a command. Give
the client one:

```rust
use std::sync::Arc;
use rda::prelude::*;
use rda::store::Store;

let clock: Arc<dyn rda_base::time::Clock> = /* the client's clock */;
let client = Client::builder(token)
    .store(Store::memory(clock))
    // ...
    .build()?;
```

`Store::memory` keeps everything in memory: fine for tests, but the
settings are gone when the bot restarts. For settings that survive a
restart, build the store on `rda_store::LocalStore` (feature `local` of
`rda-store`), which keeps them in one file:

```rust
let backend = rda_store::LocalStore::open("data/bot.redb", clock.clone(), runtime)?;
let store = Store::new(backend, clock);
```

Only one process can open a `LocalStore` file at a time.

## A settings type

Settings are a struct that serde can serialize, with a `Default` (what a
server that never changed anything gets) and a name in the store:

```rust
use rda::config::ConfigSection;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Welcome {
    enabled: bool,
    text: String,
    #[serde(default)]
    channel: Option<ChannelId>,
}

impl ConfigSection for Welcome {
    const NAME: &'static str = "welcome";
}
```

Keep the stored form compatible as the struct grows: give new fields
`#[serde(default)]`. A stored value that no longer parses makes the read
fail instead of quietly resetting a server's settings.

## Using it in commands

Take a `GuildConfig<Welcome>` parameter. It holds the settings of the
server the command was used in and derefs to `Welcome`; outside a server
the command answers that it only works in one.

```rust
/// Sets the welcome message
#[command(guild_only, default_permissions = MANAGE_GUILD)]
async fn set_welcome(ctx: Ctx, mut welcome: GuildConfig<Welcome>, text: String) -> Result {
    welcome.update(|welcome| {
        welcome.enabled = true;
        welcome.text = text.clone();
    }).await?;
    ctx.reply("Saved.").await?;
    Ok(())
}
```

`update` saves with a compare-and-set: if two admins change the settings
at the same moment, neither change is lost. The closure may run again on
the newer value, so it should only change what it is given. `reset`
deletes the server's settings.

Outside commands, `GuildConfig::<Welcome>::load(&store, guild_id)` reads
them, for example in an event handler.

Reads are cached for 30 seconds (`Store::cache_for` changes it). Changes
made through the same process are seen at once; with several processes
on one shared backend, another process's change can take up to that long
to show.
