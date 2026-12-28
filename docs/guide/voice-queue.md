# A queue for the voice client

Every call of [the voice client](voice.md) has a queue: songs that play one
after the other (feature `voice`). `rda new my-bot --template music` creates a bot that uses
all of this page.

```rust
use rda::prelude::*;
use rda::voice::Voice;
use rda::voice::queue::Song;

/// Adds a song to the queue
#[command(guild_only)]
async fn play(ctx: Ctx, State(voice): State<Voice>) -> Result {
    let channel = ctx.voice_channel().await?;
    ctx.defer().await?;
    let call = voice.join(ctx.guild_id()?, channel).await?;
    let song = Song::file("Ode to Joy", "music/ode.mp3").requested_by(ctx.user_id());
    match call.queue().push(song) {
        0 => ctx.reply("Playing it now.").await?,
        ahead => ctx.reply(format!("{ahead} songs come first.")).await?,
    };
    Ok(())
}

/// Skips the current song
#[command(guild_only)]
async fn skip(ctx: Ctx, State(voice): State<Voice>) -> Result {
    let call = voice.call(ctx.guild_id()?).or_user("Nothing is playing.")?;
    let channel = ctx.voice_channel().await?;
    ensure!(call.channel_id() == Some(channel), "Join my voice channel first.");
    match call.queue().skip() {
        Some(song) => ctx.reply(format!("Skipped {}.", song.title())).await?,
        None => ctx.reply("Nothing is playing.").await?,
    };
    Ok(())
}
```

The check in `/skip` keeps members of other channels from changing what the
listeners hear. Put it into every command that does.

A song is a title and a way to load its audio. The queue loads it while
the song before it plays, so a long queue takes little memory:

| Song | Where the audio comes from |
|---|---|
| `Song::file(title, path)` | A file on the bot's machine, read while it plays. Never build the path from what a user typed |
| `Song::bytes(title, data)` | A file in memory |
| `Song::url(title, &fetcher, link)` | [A link](#songs-from-links) |
| `Song::stream(title, &fetcher, link)` | [A radio stream](#radio) |
| `Song::new(title, \|\| async { .. })` | Your own code, which returns an `Input` |

`Song::open_file(path)`, `open_bytes(title, data)` and
`open_url(&fetcher, link)` read the title, the artist and the length from the
file, for `song.title()`, `song.artist()` and `song.duration()`:

```rust
# let call: rda::voice::Call = any();
use rda::voice::queue::Song;

let song = Song::open_file("music/ode.mp3").await?;
let text = format!("Added {} by {}.", song.title(), song.artist().unwrap_or("someone"));
call.queue().push(song);
```

## Controlling it

| Call | What it does |
|---|---|
| `queue.push(song)` | Adds a song at the end and returns how many come first |
| `queue.push_next(song)` | Adds it right after the current one |
| `queue.skip()` | Goes on with the next song |
| `queue.stop()` | Stops and empties the queue; the bot stays in the channel |
| `queue.pause()`, `queue.resume()`, `queue.is_paused()` | Pause and resume, and tell whether it is paused |
| `queue.set_volume(0.5)` | Sets the volume, for the next songs too |
| `queue.set_crossfade(secs(5))` | Blends songs into each other over that time |
| `queue.set_equalizer(..)` | [More bass and other sounds](voice.md#bass-and-treble), for the next songs too |
| `queue.set_repeat(Repeat::Queue)` | Repeats the queue; `Repeat::Song` repeats the current song |
| `queue.shuffle()`, `move_to(from, to)`, `insert(index, song)`, `remove(index)`, `clear()` | Change the waiting songs |
| `queue.current()`, `queue.upcoming()` | The current song and the waiting ones |
| `queue.track()` | The current song's `TrackHandle`: its position, `seek`, `fade_out` |

A sound played with `call.play(..)` is mixed over the queue.
`call.play_only(..)` ends the current song, and the waiting ones wait until
`queue.resume()`. With none waiting, the next one you push starts at once. The
queue ends with the call; see [how to save it](voice-saved-queue.md).

## Announcing songs

The call's events tell what the queue does. Listen once per call:
`join_or_start` joins like `join` and tells whether the call is new.

```rust
# let (ctx, voice, channel): (Ctx, rda::voice::Voice, ChannelId) = any();
use rda::voice::CallEvent;

let joined = voice.join_or_start(ctx.guild_id()?, channel).await?;
if joined.is_new {
    let mut events = joined.call.events();
    let (text_channel, http) = (ctx.channel_id(), ctx.http().clone());
    ctx.spawn(async move {
        while let Some(event) = events.next().await {
            let text = match event {
                CallEvent::SongStart { song, .. } => format!("Now playing {}.", song.title()),
                CallEvent::SongFailed { song, error, .. } => format!("Skipped {}: {error}.", song.title()),
                CallEvent::QueueEnd => "The queue is empty.".to_owned(),
                _ => continue,
            };
            let _ = text_channel.send(&http, text).await;
        }
    });
}
```

The task ends with the call. `set_volume` or `set_crossfade` for a new queue
belong in the same `if`.

## Songs from links

A link from a user can point into the network the bot runs in. A `Fetcher`
opens only what its policy allows:

```rust
# let (call, link): (rda::voice::Call, String) = any();
use rda::http::fetch::{FetchPolicy, Fetcher};
use rda::voice::queue::Song;

// Make it once and keep it in the bot's state.
let fetcher = Fetcher::new(FetchPolicy::discord_cdn().max_bytes(25 * 1024 * 1024))?;

call.queue().push(Song::url("Your song", &fetcher, link));
```

- `FetchPolicy::discord_cdn()` allows files uploaded to Discord,
  `FetchPolicy::hosts(["*.example.com"])` the hosts you name, and
  `any_public_host()` every server on the internet.
- Whatever the policy, only `https` links to public servers are opened, up
  to 10 MiB and 10 seconds. Change that with `max_bytes` and `timeout`.
- The link must lead to an audio file. Video sites do not work; use
  [Lavalink](music.md) for them.

## Radio

```rust
# let call: rda::voice::Call = any();
use rda::http::fetch::{FetchPolicy, Fetcher};
use rda::voice::queue::Song;

let fetcher = Fetcher::new(FetchPolicy::hosts(["radio.example.com"]))?;
let link = "https://radio.example.com/live.mp3";
call.queue().push(Song::stream("Example Radio", &fetcher, link));
```

- MP3 and AAC streams play, over `https` on the standard port. The link must
  lead to the audio itself or to an HLS playlist (`.m3u8`), whose hosts the
  fetcher must allow as well. Lists of stations (`.m3u`, `.pls`) do not work.
- A stream plays until the station ends it or it is skipped. A broken
  connection is made again a few times.
- For a single track without the queue, use `Input::stream(&fetcher, link)`.

## Leaving an empty channel

```rust
use rda::voice::Voice;

let voice = Voice::builder().leave_when_empty(mins(5)).build();
```

The bot leaves when it has been alone for five minutes. Other bots count as
members.

## Commands for both backends

`rda::playback::PlaybackControl` is the playback control a voice
`TrackHandle` and a Lavalink `Player` share: `pause()`, `resume()`,
`stop()`, `seek(position)`, `set_volume(percent)` and `state()`. Write a
command once against it and it works with either backend, for example
when a bot moves from its own voice client to Lavalink:

```rust
use rda::playback::PlaybackControl;

/// Pauses what plays, or resumes it.
async fn toggle_pause(player: &impl PlaybackControl) -> Result<&'static str> {
    match player.state() {
        None => Ok("Nothing is playing."),
        Some(state) if state.paused => {
            player.resume().await?;
            Ok("Resumed.")
        }
        Some(_) => {
            player.pause().await?;
            Ok("Paused.")
        }
    }
}
```

- The call's `Queue` has it too, for its current song.
- On a `TrackHandle` the commands act on that one track and never wait. Only
  `seek` fails, with `SeekError` (the input cannot seek, or the track ended).
- The volume is a percentage here: 100 is unchanged (gain 1.0), 50 half,
  up to 1000 (gain 10.0); higher values are lowered to 1000.
- `state()` gives `paused`, `position` and `volume`, or `None` when nothing
  plays.

If a song stutters, look at `call.stats().frames_underrun`: it counts the
moments the machine was too busy to decode in time.

## One source in many calls

`Shared` plays one input in many calls at the same time, such as a radio
station or an announcement. The audio is read and encoded once, however
many servers hear it, and each call has its own track and volume:

```rust
# let calls: Vec<rda::voice::Call> = any();
use rda::voice::input::{Input, Shared};

let anthem = Shared::new(Input::bytes(std::fs::read("anthem.opus")?)?);
for call in &calls {
    call.play(anthem.input());
}
```
