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
Lavalink.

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
    #[option(desc = "A URL or a search")] query: String,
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
        Enqueued::Queued { position } => ctx.reply(format!("Queued **{title}** at #{position}")),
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
  search match.
- `join` sends the voice state and waits until the node has the voice
  connection. It fails after 10 seconds when Discord does not answer, for
  example when the bot lacks the Connect permission or the channel is full.
  The bot joins deafened, as music bots do. Calling `join` again moves the
  bot to the new channel, or keeps it where it is.
- `enqueue` plays the track when nothing plays, and otherwise puts it at
  the end of the server's queue (see below).

The `Player` handles playback: `pause(true)`, `pause(false)`,
`seek(secs(30))`, `set_volume(50)` (100 is normal, up to 1000), `stop()`,
and `destroy()` (same as `lavalink.leave(guild)`), which leaves the
channel. `play(&track)` plays a track right away, replacing the current
one; `play_with(&track, data)` attaches your own JSON (such as who asked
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
[Voice without Lavalink](voice.md#commands-for-both-backends)) share:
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
async fn skip_ahead<P: PlaybackControl>(player: &P, by: Duration) -> Result<String, P::Error> {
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

## The queue

Every player has a queue. `enqueue(track)` adds a track (`enqueue_all`
adds a playlist's tracks), and the next one starts by itself when a track
finishes or fails to load:

| Call | What it does |
|---|---|
| `player.enqueue(track)` | Plays now (`Enqueued::Playing`), or queues it (`Enqueued::Queued { position }`, 1 is next) |
| `player.skip()` | Plays the next queued track and returns it; `None` (and stops) when the queue is empty |
| `player.stop()` | Stops and empties the queue; the bot stays in the channel |
| `player.now_playing()` | The current track |
| `player.queue()` | The queued tracks, next first |
| `player.set_repeat(Repeat::Track)` | Repeats the current track; `Repeat::Queue` puts finished and skipped tracks back at the end |
| `player.with_queue(\|queue\| queue.remove(2))` | Any other change, on the `Queue` itself |

The queue belongs to the player: it ends when the bot leaves the channel
(or is disconnected), and moves with the player when its node goes down.
After `stop()`, a replacing `play()` or `skip()`, nothing starts by
itself, so a command that changes the track never skips twice.

To keep queues of your own instead (for example in a database), use
`rda::lavalink::queue::Queue` directly and advance it when a track ends:

```rust
# use rda::lavalink::LavalinkEvent;
# use rda::lavalink::model::Event;
# use rda::lavalink::queue::Queue;
# let lavalink: rda::lavalink::Lavalink = any();
# let queues: std::sync::Mutex<std::collections::HashMap<GuildId, Queue>> = any();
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

A player whose own queue is empty, with repeat off, never starts a track
by itself, so the two do not get in each other's way.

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
# let player: rda::lavalink::Player = any();
use rda::lavalink::model::filters::{EqualizerBand, Filters, Timescale};

// A bass boost and a faster, higher "nightcore" sound.
let filters = Filters::default()
    .equalizer([EqualizerBand::new(0, 0.25), EqualizerBand::new(1, 0.2)])
    .timescale(Timescale::new(1.2, 1.2, 1.0));
player.set_filters(filters).await?;
// All off again:
player.set_filters(Filters::default()).await?;
```

## Several nodes and failover

Add more nodes to spread the load and survive a node going down:

```rust
# use rda::lavalink::Lavalink;
# use rda::lavalink::node::NodeConfig;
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
