# Music with Lavalink

RDA bots play music through [Lavalink](https://lavalink.dev), a standalone
audio server. Lavalink loads tracks, decodes and encodes them and sends the
audio to Discord; the bot only tells it what to play. The bot itself needs
no audio libraries, and the audio work can run on another machine.

This chapter sets up a Lavalink server, connects a bot to it, and builds a
small music bot with a queue. The complete bot is the `music` example.

## Running a Lavalink server

Lavalink is a Java program (Java 17 or newer). The easiest way to run it is
its Docker image:

```sh
docker run -d --name lavalink -p 2333:2333 \
  -e LAVALINK_SERVER_PASSWORD=change-me \
  ghcr.io/lavalink-devs/lavalink:4
```

Or download `Lavalink.jar` from the Lavalink releases and start it next to
an `application.yml`:

```yaml
server:
  port: 2333
lavalink:
  server:
    password: "change-me"
```

RDA speaks the Lavalink **v4** protocol; Lavalink 3 servers do not work.

Which sources a server can play depends on its configuration and plugins.
HTTP URLs to audio files always work. Searches such as `ytsearch:` or
`scsearch:` need the matching source or plugin on the server. Only play
content you have the rights to, and follow the terms of the services you
load from.

## Connecting the bot

Enable the `lavalink` feature:

```toml
[dependencies]
rda = { version = "0.1", features = ["lavalink"] }
```

Build a `Lavalink` client with your nodes and give it to the client
builder:

```rust
use rda::lavalink::Lavalink;
use rda::lavalink::node::NodeConfig;
use rda::prelude::*;

let lavalink = Lavalink::builder()
    .node(NodeConfig::new("main", "localhost:2333", "change-me"))
    .build()?;

Client::builder(Token::from_env()?)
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

Use `NodeConfig::secure(true)` for a node behind HTTPS, for example a hosted
Lavalink.

## Joining and playing

A command finds the user's voice channel in the cache (with voice states
kept, as above), joins it and plays a track:

```rust
/// Plays a song
#[command(guild_only)]
async fn play(
    ctx: Ctx,
    cache: Arc<Cache>,
    State(lavalink): State<Lavalink>,
    #[option(desc = "A URL or a search")] query: String,
) -> Result {
    let guild = ctx.guild_id()?;
    ctx.defer().await?;
    let channel = cache
        .guild(guild)
        .and_then(|guild| guild.voice_state(ctx.user_id()))
        .and_then(|state| state.channel_id)
        .or_user("Join a voice channel first.")?;
    let track = lavalink
        .load(&query)
        .await?
        .first()
        .cloned()
        .or_user("Nothing was found.")?;
    let player = match lavalink.player(guild) {
        Some(player) => player,
        None => lavalink.join(guild, channel).await?,
    };
    player.play(&track).await?;
    ctx.reply(format!("Playing **{}**", track.info.title)).await?;
    Ok(())
}
```

- `load` returns a `LoadResult`: one track, a playlist, search results,
  nothing (`Empty`) or an error with a message. `first()` picks the track
  to play: the track, the playlist's selected (or first) track, or the best
  search match.
- `join` sends the voice state and waits until the node has the voice
  connection. It fails after 10 seconds when Discord does not answer, for
  example when the bot lacks the Connect permission or the channel is full.
  The bot joins deafened, as music bots do.
- Calling `join` again with another channel moves the bot.

The `Player` handles playback: `pause(true)`, `pause(false)`,
`seek(secs(30))`, `set_volume(50)` (100 is normal, up to 1000), `stop()`,
and `destroy()` (same as `lavalink.leave(guild)`), which leaves the
channel. `play_with(&track, data)` attaches your own JSON (such as who
asked for the song), which comes back in the track's events.
`player.snapshot()` tells what is playing and the position.

## A queue

Lavalink plays one track at a time. `rda::lavalink::queue::Queue` holds what
comes next; keep one per server and advance it when a track ends:

```rust
let mut events = lavalink.events();
while let Some(event) = events.recv().await {
    if let LavalinkEvent::Player(Event::TrackEnd { guild_id, track, reason, .. }) = event {
        let next = queues.lock().unwrap().entry(guild_id).or_default().advance(Some(&track), &reason);
        if let (Some(next), Some(player)) = (next, lavalink.player(guild_id)) {
            player.play(&next).await?;
        }
    }
}
```

`advance` starts the next track only when the last one finished or failed
to load: after `stop()` or a replacing `play()` it returns nothing, so a
"skip" command that plays the next track itself does not skip twice.
`set_repeat(Repeat::Track)` repeats the current track, and
`Repeat::Queue` puts finished tracks at the end.

## Events

`lavalink.events()` gives a stream of `LavalinkEvent`s:

| Event | Meaning |
|---|---|
| `Player(Event::TrackStart { .. })` | A track started |
| `Player(Event::TrackEnd { reason, .. })` | A track ended: finished, failed to load, stopped, replaced or cleaned up |
| `Player(Event::TrackException { exception, .. })` | A track failed while playing; `exception.severity` says whether the message is meant for users |
| `Player(Event::TrackStuck { .. })` | No audio arrived for a while |
| `Player(Event::WebSocketClosed { code, .. })` | Discord closed the node's voice connection |
| `PlayerDisconnected { guild_id }` | The bot left voice (kicked, channel deleted); the player is gone |
| `NodeReady`, `NodeDown`, `PlayerMoved` | Node connections and failover |

## Filters

Filters change the sound: volume, a 15-band equalizer, timescale (speed,
pitch, rate), tremolo, vibrato, rotation, distortion, channel mix, low pass,
and plugin filters. `set_filters` replaces all filters at once:

```rust
use rda::lavalink::model::filters::{EqualizerBand, Filters, Timescale};

// A bass boost and a faster, higher "nightcore" sound.
let filters = Filters::default()
    .equalizer([EqualizerBand::new(0, 0.25), EqualizerBand::new(1, 0.2)])
    .timescale(Timescale { speed: 1.2, pitch: 1.2, rate: 1.0 });
player.set_filters(filters).await?;
// All off again:
player.set_filters(Filters::default()).await?;
```

## Several nodes and failover

Add more nodes to spread the load and survive a node going down:

```rust
Lavalink::builder()
    .node(NodeConfig::new("eu-1", "lavalink-1.internal:2333", "change-me"))
    .node(NodeConfig::new("eu-2", "lavalink-2.internal:2333", "change-me"))
    .build()?
```

- New players go to the least loaded connected node, judged by the load
  each node reports (playing players, CPU, missing audio frames).
- Each node session is resumable for 60 seconds
  (`NodeConfig::resume_timeout`): after a short network drop the node keeps
  playing and the client resumes the session.
- When a node's connection drops and another node is connected, its
  players move there and continue at the same position (a short gap is
  audible). If the node comes back with its session, the moved players are
  removed from it so nothing plays twice. A node that restarted gets its
  remaining players back.
- `lavalink.nodes()` shows each node's state and load.

## Troubleshooting

| Problem | Cause and fix |
|---|---|
| `no Lavalink node is connected` | The server is not running, the address is wrong, or the password differs from `application.yml`. Nodes connect only after the bot's first shard is ready |
| `Discord sent no voice connection ... in time` | The bot cannot join the channel: check its Connect permission and the channel's user limit |
| `Nothing was found.` for searches | The server has no source for that search prefix; add the plugin, or play a direct URL |
| The bot joins but stays silent | The Lavalink server cannot reach Discord's voice servers (UDP); check its firewall |
