# Per-guild settings

Most bots let each server change a few things: a welcome text, a log
channel, which features are on. RDA keeps such settings in a **store**
and hands them to commands as a typed parameter.

## A store

A store is where the bot keeps data that must outlive a command. Give
the client one:

```rust
use rda::prelude::*;
use rda::store::Store;

let client = Client::from_env()?
    .store(Store::in_memory())
    // ...
    .build()?;
```

`Store::in_memory` keeps everything in memory: fine for trying things
out, but the settings are gone when the bot restarts. For settings that
survive a restart, use `Store::local` (feature `local-store` of `rda`),
which keeps them in one file:

```toml
rda = { version = "0.1", features = ["local-store"] }
```

```rust
let store = Store::local("data/bot.redb")?;
```

Only one process can open the file at a time. A test that runs the bot
on a test clock gives the store that clock: `Store::memory(clock)`.

## A settings type

Settings are a struct that serde can serialize, with a `Default` (what a
server that never changed anything gets) and a name in the store:

(Run `cargo add serde --features derive` first.)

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
# use rda::config::ConfigSection;
# #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
# struct Welcome { enabled: bool, text: String, channel: Option<ChannelId> }
# impl ConfigSection for Welcome { const NAME: &'static str = "welcome"; }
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

## Using it in event handlers

An event has no server of its own to read the settings for, so ask
for the event's server with `EventCtx::guild_config`:

```rust
# use rda::config::ConfigSection;
# #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
# struct Welcome { enabled: bool, text: String, channel: Option<ChannelId> }
# impl ConfigSection for Welcome { const NAME: &'static str = "welcome"; }
# let client: ClientBuilder = any();
client.on(async |member: GuildMemberAdd, ctx: EventCtx| {
    let welcome = ctx.guild_config::<Welcome>(member.guild_id).await?;
    if welcome.enabled
        && let Some(channel) = welcome.channel
    {
        channel.send(&ctx, welcome.text.clone()).await?;
    }
    Ok(())
})
```

Elsewhere (a task, a job, a background loop) `GuildConfig::<Welcome>::load(&store, guild_id)`
reads them from a `Store` you hold, and `GuildConfig::<Welcome>::delete` removes
them, for example when the bot leaves the server.

Reads are cached for 30 seconds (`Store::cache_for` changes it). Changes
made through the same process are seen at once; with several processes
on one shared backend, another process's change can take up to that long
to show.

## Turning plugins on and off per server

A plugin that calls `app.toggleable(Toggle::On)` in its `build` can be
switched off in a server at run time, without a restart:

```rust
# /// Plays a song
# #[command]
# async fn play(ctx: Ctx) -> Result { Ok(()) }
# /// Skips the song
# #[command]
# async fn skip(ctx: Ctx) -> Result { Ok(()) }
use rda::plugin::{PluginToggles, Toggle};

struct Music;

impl Plugin for Music {
    fn name(&self) -> &'static str {
        "music"
    }

    fn build(self, app: &mut App) -> Result {
        app.toggleable(Toggle::On).commands((play, skip));
        Ok(())
    }
}

/// Turns the music features on or off in this server
#[command(guild_only, default_permissions = MANAGE_GUILD)]
async fn music(ctx: Ctx, State(store): State<Store>, on: bool) -> Result {
    PluginToggles::new(&store).set("music", ctx.guild_id()?, on).await?;
    ctx.reply(if on { "Music is on." } else { "Music is off." }).await?;
    Ok(())
}
```

While the plugin is off in a server, its commands and component clicks
there answer "This feature is turned off in this server." Its event
handlers still run (check `PluginToggles::is_enabled` in them if they
should stop too), and its commands stay registered with Discord.
`Toggle::Off` makes a plugin opt-in: off until a server turns it on.
Give the plugin a fixed `name`, since the switch is stored under it.
