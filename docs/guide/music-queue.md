# The music queue

What happens after the first song: the queue, its events and filters. You
need the `lavalink` feature and the server from [Music with
Lavalink](music.md).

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
| `player.with_queue(\|queue\| queue.shuffle())` | Any other change, on the `Queue` itself: `move_to`, `insert`, `remove`, `clear` |

The queue belongs to the player: it ends when the bot leaves the channel
(or is disconnected), and moves with the player when its node goes down.
After `stop()`, a replacing `play()` or `skip()`, nothing starts by
itself, so a command that changes the track never skips twice.

To keep queues of your own instead (for example in a database), use
`rda::lavalink::queue::Queue` directly and advance it when a track ends
(`lavalink.players()` lists all players, to save theirs):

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
| `Player(Event::WebSocketClosed { code, .. })` | Discord closed the node's voice connection. For 4006 and 4009 the player asks for a new one by itself |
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
