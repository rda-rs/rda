# A queue that survives a restart

The [queue](voice-queue.md) of the `voice` feature lives in memory: after an update of the bot it is
empty. This page keeps it, in a file or in your database.

Give every song a **key**, a text from which you can make the song again: its
link, or its row in your database.

```rust
use rda::voice::Call;
use rda::voice::queue::Song;

/// Makes the song for `key`, here a file name.
fn song(key: &str) -> Song {
    Song::file(key, format!("music/{key}.mp3")).with_key(key)
}

/// What to save: the keys, the current song first, and where it is.
fn saved(call: &Call) -> (Vec<String>, Duration) {
    let queue = call.queue();
    let position = queue.track().map(|track| track.position()).unwrap_or_default();
    let songs = queue.current().into_iter().chain(queue.upcoming());
    let keys = songs.filter_map(|song| song.key().map(str::to_owned)).collect();
    (keys, position)
}

/// Goes on where it was.
fn restore(call: &Call, keys: &[String], position: Duration) {
    let mut songs: Vec<Song> = keys.iter().map(|key| song(key)).collect();
    if let Some(first) = songs.first_mut() {
        *first = first.clone().start_at(position);
    }
    call.queue().extend(songs);
}
```

## When to save

- When the queue changes: after your `/play`, `/skip` and `/move` commands, and
  at every `CallEvent::SongStart` and `CallEvent::QueueEnd`
  ([events of the call](voice-queue.md#announcing-songs)).
- When the bot stops, for the position: save every call in
  [`ClientBuilder::on_stopped`](events.md#lifecycle-events), or every
  minute if a crash should not lose more than that. All `on_stopped` handlers
  together have five seconds. `voice.calls()` lists the calls:

```rust
# use rda::prelude::*;
# use rda::voice::{Call, Voice};
# fn saved(call: &Call) -> (Vec<String>, Duration) { any() }
# fn build() -> Result {
let client = Client::from_env()?.voice(Voice::new()).on_stopped(async |stopped: rda::client::Stopped| {
    for call in stopped.state::<Voice>()?.calls() {
        let (keys, position) = saved(&call);
        let text = format!("{}\n{}", position.as_secs(), keys.join("\n"));
        std::fs::write(format!("queues/{}.txt", call.guild_id()), text)?;
    }
    Ok(())
});
# Ok(()) }
```

Save the server and the channel with it. At the start, join the channel again
and call `restore`.

A radio stream has no position: it starts wherever the station is.

## Let members change the order

`queue.move_to(from, to)` moves a waiting song and `queue.insert(index, song)`
puts one in between. The next song is number 0.

```rust
use rda::prelude::*;
use rda::voice::Voice;

/// Moves a song to the front
#[command(guild_only)]
async fn next(ctx: Ctx, State(voice): State<Voice>, number: u16) -> Result {
    let call = voice.call(ctx.guild_id()?).or_user("Nothing is playing.")?;
    let index = usize::from(number).saturating_sub(1);
    let song = call.queue().move_to(index, 0).or_user("There is no such song.")?;
    ctx.reply(format!("{} is next.", song.title())).await?;
    Ok(())
}
```
