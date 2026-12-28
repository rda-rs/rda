# Per-guild settings

Most bots let each server change a few things: a welcome text, a log
channel, which features are on. RDA keeps such settings in a **store**
and hands them to commands as a typed parameter.

## A store

`Store::local` keeps data in one file. It needs a feature of `rda`:

```sh
cargo add rda --features local-store
```

Give the store to the client in `main`:

```rust
use rda::prelude::*;
use rda::store::Store;

Client::from_env()?
    .store(Store::local("data/bot.redb")?)
    // ... your commands ...
    .run()
    .await?;
```

The path starts at the folder the bot runs in; on a server, the service of
[Put it online](put-online.md#4-run-it-as-a-service) sets it. Only one process
can open the file at a time.

`Store::in_memory()` needs no feature and no file, but forgets everything
when the bot stops. A test that runs the bot on a test clock gives the store
that clock: `Store::in_memory_with_clock(clock)`.

This store is for settings: a few values per server. Points, tickets and
other data that grows belong in a [database](database.md).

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

## Changing the settings type later

What servers saved must still fit the struct after an update. A stored
value that no longer parses makes the read fail instead of quietly
resetting a server's settings.

| Change | What to do |
|---|---|
| A new field | `#[serde(default)]` |
| A renamed field | `#[serde(alias = "old_name")]` |
| Another type for a field | convert the old form in `migrate` |
| Another `NAME` | list the old one in `FORMER_NAMES` |

```rust
use rda::config::ConfigSection;
use rda::model::raw::RawValue;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Logging {
    // It was `channel`, one channel only.
    channels: Vec<ChannelId>,
}

impl ConfigSection for Logging {
    const NAME: &'static str = "logging";
    const FORMER_NAMES: &'static [&'static str] = &["log"];

    // Called only when the stored value does not parse as `Logging`.
    fn migrate(stored: &RawValue) -> Option<Self> {
        let channel = stored.get("channel")?.to_typed().ok()?;
        Some(Self { channels: vec![channel] })
    }
}
```

`update` leaves stored fields alone that the struct does not have, so an
older build that runs beside the new one, or after you go back, does not
delete what the new one saved. It also means that the value of a field you
removed stays in the store until `reset`.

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
    let here = ctx.channel_id();
    welcome.update(|welcome| {
        welcome.enabled = true;
        welcome.text = text.clone();
        welcome.channel = Some(here);
    }).await?;
    ctx.reply("Saved. New members are welcomed in this channel.").await?;
    Ok(())
}
```

`update` saves with a compare-and-set: if two admins change the settings
at the same moment, neither change is lost. The closure runs on the
newest stored value and may run again when somebody else saves first.
`reset` deletes the server's settings.

## Using it in event handlers

An event has no server of its own to read the settings for, so ask
for the event's server with `ctx.guild_config`, which every context has:

```rust
# use rda::config::ConfigSection;
# #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
# struct Welcome { enabled: bool, text: String, channel: Option<ChannelId> }
# impl ConfigSection for Welcome { const NAME: &'static str = "welcome"; }
# let client: ClientBuilder = any();
use rda::model::format::fill;

client.on(async |member: GuildMemberAdd, ctx: EventCtx| {
    let welcome = ctx.guild_config::<Welcome>(member.guild_id).await?;
    if welcome.enabled
        && let Some(channel) = welcome.channel
    {
        let text = fill(&welcome.text, |name| match name {
            "member" => Some(member.user.mention().to_string()),
            _ => None,
        });
        channel.send(&ctx, text).await?;
    }
    Ok(())
})
```

`fill` puts the member in for `{member}`. The handler needs the Server Members
intent: see [Intents](intents.md).

Without a context, `GuildConfig::<Welcome>::load(&store, guild_id)`
reads them from a `Store` you hold.

Reads are cached for 30 seconds (`Store::cache_for` changes it), so a change
made by another process can take that long to show.

## All settings of a server at once

`State<GuildConfigs>` knows all settings types declared on the client or by
plugins. Use it to delete everything when the bot leaves a server:

```rust
# use rda::config::ConfigSection;
# #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
# struct Welcome { text: String }
# impl ConfigSection for Welcome { const NAME: &'static str = "welcome"; }
# let client: ClientBuilder = any();
use rda::config::GuildConfigs;
use rda::store::Store;

client
    .guild_config::<Welcome>()
    .on(async |left: GuildLeft, configs: State<GuildConfigs>, store: State<Store>| {
        configs.delete(&store, left.guild_id).await?;
        Ok(())
    })
```

For servers that removed the bot while it was offline, `GuildLeft` comes at the
next start. That needs a store that is not in memory only.

`configs.export(&store, guild).await?.to_json()` makes a backup, and
`configs.import(..)` saves one, in any server; `remove::<Welcome>()` leaves
settings out.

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
async fn music(ctx: Ctx, State(toggles): State<PluginToggles>, on: bool) -> Result {
    toggles.switch("music", ctx.guild_id()?, on).await?;
    ctx.reply(if on { "Music is on." } else { "Music is off." }).await?;
    Ok(())
}
```

While the plugin is off in a server, its commands and component clicks
there answer "This feature is turned off in this server." Its commands stay
registered with Discord. With `Toggle::Off` a plugin is off until a server
turns it on.

- Event handlers added with `app.on_enabled(..)` skip servers where the plugin
  is off. Those added with `app.on(..)`, tasks and jobs run everywhere; ask
  `ctx.plugin_enabled::<Music>(guild).await?` in them where it matters.
- Give the plugin a fixed `name`, since the switch is stored under it. The
  default name changes when the type is renamed or moved, and every server's
  choice would be lost.
- `toggles.plugins()` lists the plugins that can be switched, for a command
  that shows them or offers them as choices.
- `toggles.set_everywhere("music", false)` turns the plugin off for the whole
  bot, in direct messages too, until you call it with `true`: for the day a
  service it needs is down. The servers' own choices stay stored.

A web dashboard on the same store uses `PluginToggles::new(&store)`.
