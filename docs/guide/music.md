# Music with Lavalink

RDA bots play music through [Lavalink](https://lavalink.dev), a standalone
audio server. Lavalink loads tracks, decodes and encodes them and sends the
audio to Discord; the bot only tells it what to play. The bot itself needs
no audio libraries, and the audio work can run on another machine.

This page sets up a Lavalink server, connects a bot to it and plays a
song; [The music queue](music-queue.md) comes next. The complete bot is
the `music` example.

## Running a Lavalink server

Lavalink is a Java program (Java 17 or newer). The easiest way to run it is
its Docker image:

```sh
docker run -d --name lavalink -p 127.0.0.1:2333:2333 \
  -e LAVALINK_SERVER_PASSWORD=change-me \
  -e LAVALINK_SERVER_SOURCES_HTTP=false \
  ghcr.io/lavalink-devs/lavalink:4
```

Choose a password of your own. `127.0.0.1` lets only this machine reach the
server: anyone who can reach it and knows the password can use it.

Or download `Lavalink.jar` from the Lavalink releases and start it next to
an `application.yml`:

```yaml
server:
  port: 2333
  address: 127.0.0.1
lavalink:
  server:
    password: "change-me"
    sources:
      http: false
```

RDA speaks the Lavalink **v4** protocol; Lavalink 3 servers do not work.

Which sources a server can play depends on its configuration and plugins.
Searches such as `ytsearch:` or `scsearch:` need the matching source or
plugin on the server. The `http` source plays any URL to an audio file.
**Leave it off when members choose what to play:** a member could make the
server open addresses inside your network, such as
`http://localhost:8080`. Only play
content you have the rights to, and follow the terms of the services you
load from.

## Connecting the bot

Enable the `lavalink` feature:

```sh
cargo add rda --features lavalink
```

Build a `Lavalink` client with your nodes and give it to the client
builder:

```rust
# /// Plays a song
# #[command]
# async fn play(ctx: Ctx) -> Result { Ok(()) }
use rda::lavalink::Lavalink;
use rda::lavalink::node::NodeConfig;
use rda::prelude::*;

let lavalink = Lavalink::builder()
    .node(NodeConfig::new("main", "localhost:2333", "change-me"))
    .build()?;

Client::from_env()?
    .lavalink(lavalink)
    .cache(rda::cache::CachePolicy::default().voice_states(true))
    .commands(play)
    .run()
    .await?;
```

`ClientBuilder::lavalink` does three things:

- it forwards the bot's own voice events (`VOICE_STATE_UPDATE` and
  `VOICE_SERVER_UPDATE`) to Lavalink as soon as they arrive, ahead of the
  event handler queues, so joining a channel is fast even in a busy server;
- it lets Lavalink send the bot's voice state (join, move, leave) on the
  right shard;
- it provides the client to handlers as `State<Lavalink>`.

It also adds the `GUILD_VOICE_STATES` intent. The nodes connect once the
first shard is ready, because Lavalink needs the bot's user ID.

Use `NodeConfig::secure()` for a node behind HTTPS, for example a hosted
Lavalink. For a bot that must not stop when one server does, see
[Several Lavalink servers](lavalink-nodes.md).

## Joining and playing

A command finds the user's voice channel, joins it and plays a track or
queues it:

```rust
use rda::lavalink::{Enqueued, Lavalink};

/// Plays a song
#[command(guild_only)]
async fn play(
    ctx: Ctx,
    State(lavalink): State<Lavalink>,
    #[option(desc = "A link or a search")] query: String,
) -> Result {
    let channel = ctx.voice_channel().await?;
    ctx.defer().await?;
    let track = lavalink
        .load(&query)
        .await?
        .first()
        .cloned()
        .or_user("Nothing was found.")?;
    let player = lavalink.join(ctx.guild_id()?, channel).await?;
    let title = track.info.title.clone();
    match player.enqueue(track).await? {
        Enqueued::Queued { position, .. } => ctx.reply(format!("Queued **{title}** at #{position}")),
        _ => ctx.reply(format!("Playing **{title}**")),
    }
    .await?;
    Ok(())
}
```

- `ctx.voice_channel()` is the channel the user is in. Users who are in
  none get "You are not in a voice channel." (in German for German
  users; the key `rda-not-in-voice` translates it) and the handler stops.
  It reads the cache when it keeps voice states (as above), and otherwise
  asks Discord.
- `load` returns a `LoadResult`: one track, a playlist, search results,
  nothing (`Empty`) or an error with a message. `first()` picks the track
  to play: the track, the playlist's selected (or first) track, or the best
  search match. `playlist_or_first()` gives every track of a playlist.
- `join` sends the voice state and waits until the node has the voice
  connection. It fails after 10 seconds when Discord does not answer, for
  example when the bot lacks the Connect permission or the channel is full.
  The bot joins deafened, as music bots do. Calling `join` again moves the
  bot to the new channel; in the channel it is in already, `join` returns at
  once. When Discord does not answer a move, the player goes on where it was.
- `enqueue` plays the track when nothing plays, and otherwise puts it at
  the end of the server's [queue](music-queue.md).

The `Player` handles playback: `pause()`, `resume()`,
`seek(secs(30))`, `set_volume(50)` (100 is normal, up to 1000), `stop()`,
and `destroy()` (same as `lavalink.leave(guild)`), which leaves the
channel. `play(&track)` plays a track right away, replacing the current
one; `play(&track).user_data(data)` attaches your own JSON (such as who asked
for the song), which comes back in the track's events.
`player.snapshot()` tells what is playing and the position. Commands for
a server where the bot is not in voice get no player:

```rust
# let (ctx, lavalink): (Ctx, rda::lavalink::Lavalink) = any();
let player = lavalink.player(ctx.guild_id()?).or_user("Nothing is playing.")?;
```

## Commands for both backends

`rda::playback::PlaybackControl` is the playback control a Lavalink
`Player` and a `TrackHandle` of RDA's own voice client (see
[Voice without Lavalink](voice-queue.md#commands-for-both-backends)) share:
`pause()`, `resume()`, `stop()`, `seek(position)`, `set_volume(percent)`
and `state()`. A command written against it works with either backend:

```rust
# use rda::lavalink::Lavalink;
use rda::playback::PlaybackControl;

/// Skips ahead 30 seconds
#[command(guild_only)]
async fn forward(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    let player = lavalink.player(ctx.guild_id()?).or_user("Nothing is playing.")?;
    ctx.reply(skip_ahead(&player, secs(30)).await?).await?;
    Ok(())
}

/// Works the same on a voice `TrackHandle`.
async fn skip_ahead(player: &impl PlaybackControl, by: Duration) -> Result<String> {
    let Some(state) = player.state() else {
        return Ok("Nothing is playing.".to_owned());
    };
    player.seek(state.position + by).await?;
    Ok(format!("Now at {}s.", (state.position + by).as_secs()))
}
```

- Each command is one request to the node, like the `Player` methods it
  calls. `stop()` also empties the player's queue, as `player.stop()`
  does; the bot stays in the channel.
- `set_volume(percent)` takes 0 to 1000 (100 is normal); higher values
  are lowered to 1000, Lavalink's maximum.
- `state()` reads `player.snapshot()`: `None` when no track plays or the
  player was destroyed. A seek on a track that cannot seek (a live
  stream) is ignored by Lavalink and does not fail.
- Queue, filters, search and nodes stay Lavalink-only.

## Troubleshooting

| Problem | Cause and fix |
|---|---|
| `no Lavalink node is connected` | The server is not running, the address is wrong, or the password differs from `application.yml`. Nodes connect only after the bot's first shard is ready |
| `Discord sent no voice connection ... in time` | The bot cannot join the channel: check its Connect permission and the channel's user limit |
| `Nothing was found.` for searches | The server has no source for that search prefix; add the plugin |
| The bot joins but stays silent | The Lavalink server cannot reach Discord's voice servers (UDP); check its firewall |
