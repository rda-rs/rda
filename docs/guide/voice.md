# Voice without Lavalink

The `voice` feature of `rda` connects the bot to voice channels itself,
without a Lavalink server. It plays audio files (Opus, MP3, AAC, FLAC,
Vorbis, WAV) and raw PCM, mixes several tracks with their own volume, and
speaks Discord's end-to-end encryption (DAVE), which Discord requires in
voice channels. Read
[What works and what does not](#what-works-and-what-does-not) before you
build on it. Music bots that search for songs or play from video sites use
[Lavalink](music.md).

Enable the feature:

```toml
[dependencies]
rda = { version = "0.1", features = ["voice"] }
```

The voice client lives in `rda::voice` (it is the `rda-voice` crate). It
builds libopus from source, so besides the C toolchain it needs CMake.

## Connecting the voice manager

`Voice` is the voice manager. It keeps one `Call` per guild. Give it to the
client builder as the voice backend; the client then hands it the bot's
voice events (before any handler queue, so joining in a busy guild does not
wait behind other events) and lets it send voice states on the right
shard:

```rust
use rda::prelude::*;
use rda::voice::Voice;

let client = Client::from_env()?.voice(Voice::new()).build()?;
```

`.voice(..)` makes the manager the client's voice backend, provides it to
handlers as `State<Voice>` and adds the `GUILD_VOICE_STATES` intent.

## Joining and playing

```rust
use rda::voice::input::Input;
use rda::voice::Voice;

/// Plays the intro in your voice channel
#[command(guild_only)]
async fn intro(ctx: Ctx, State(voice): State<Voice>) -> Result {
    let channel = ctx.voice_channel().await?;
    ctx.defer().await?;
    let call = voice.join(ctx.guild_id()?, channel).await?;
    call.play(Input::bytes(std::fs::read("intro.opus")?)?);
    ctx.reply("Playing the intro.").await?;
    Ok(())
}
```

- `ctx.voice_channel()` is the voice channel the user is in; users who
  are in none get "You are not in a voice channel." and the handler
  stops. It reads the cache when it keeps members' voice states
  (`CachePolicy::default().voice_states(true)`), and otherwise asks
  Discord.
- `join` sends the voice state and returns once the voice connection is
  ready, in an end-to-end encrypted call once the bot has its key (see
  [End-to-end encryption](voice-encryption.md#end-to-end-encryption-dave)). It fails after the join timeout (10 seconds, see
  `Voice::builder().join_timeout(..)`) when Discord does not answer, for
  example because the bot may not connect to the channel or the channel
  is full, and the bot leaves again.
- Calling `join` again in the same guild moves the call to the new
  channel. In the channel it is in already it returns at once, so every
  `/play` can call it. When Discord does not answer a move, `join` fails and
  the call goes on where it was, with its music.
- The bot joins deafened, unless the voice manager receives audio (see
  [Receiving and recording](voice-recording.md)).
- `call.play(input)` starts a track and returns its `TrackHandle`; see
  [Tracks and mixing](#tracks-and-mixing). `leave` (or
  `voice.leave(guild)`) ends the call.
- `call.events()` reports `Connected`, `Reconnecting`, `Disconnected`
  with a reason, and `TrackEnd` with the track's ID. `call.stats()` counts the frames sent,
  dropped because the sender ran late, and dropped by the socket or
  because they could not be end-to-end encrypted yet.

## Tracks and mixing

A call plays any number of tracks at once:

```rust
# let call: rda::voice::Call = any();
use rda::voice::input::Input;

let music = call.play(Input::bytes(std::fs::read("music.opus")?)?);
music.set_volume(0.3);
let chime = call.play(Input::bytes(std::fs::read("chime.wav")?)?);
chime.ended().await;
music.set_volume(1.0);
```

- `call.play(input)` adds a track next to the ones playing;
  `call.play_only(input)` ends the others first (`TrackEnd::Replaced`).
- The `TrackHandle` pauses, resumes and stops its track, sets its volume
  (1.0 is unchanged, 0.5 half the amplitude), seeks (`seek(position)`,
  for inputs that can) and reports its `position()` and why it ended
  (`end()`, or wait with `ended().await`).
- `music.fade_to(0.3, secs(1))` changes the volume evenly,
  `music.fade_out(secs(3))` ends the track that way, and
  `call.fade_in(input, secs(3))` starts one.
- `music.repeat(2)` plays the track two more times,
  `music.repeat(TrackHandle::ENDLESS)` until it is stopped.
- `music.reached(position).await` waits until the track is there, so with
  `music.duration()` the bot can act ten seconds before the end.
- `call.set_bitrate(64_000)` changes the quality of what the call encodes
  (128 000 bits per second by default).
- `call.pause()`, `call.resume()` and `call.stop()` act on all tracks.
- `call.set_self_mute(true)` and `call.set_self_deaf(true)` change what
  Discord shows for the bot; `call.channel_id()` is its channel now and
  `call.latency()` the round trip to the voice server.
- To play songs one after the other, use
  [the call's queue](voice-queue.md).
- A single Opus track at volume 1.0 is sent as it is, without decoding:
  the cheapest way to play. Anything else is decoded, mixed, clipped and
  encoded again with libopus. Mixing needs the `mixer` feature (on by
  default), which builds libopus from source: the build needs CMake and
  a C compiler (on Windows, Visual Studio's C++ tools). Without the
  feature, only Opus input plays, one track at a time, and the volume is
  ignored.

## Bass and treble

```rust
# let music: rda::voice::TrackHandle = any();
use rda::voice::Equalizer;

music.set_equalizer(&Equalizer::new().bass(8.0).treble(-2.0));
```

Gains are in decibels: +6 doubles the amplitude, -6 halves it.
`band(1_000.0, 3.0)` raises what is around 1000 Hz, and `Equalizer::new()`
alone turns it off again. Strong gains distort, so lower the volume a little.

## Audio inputs

`Input::bytes(data)` reads a file from memory and picks the reader by its
first bytes. `Input::file(path)` does the same with a file that it reads
from the disk while it plays, for recordings of hours, and
`Input::reader(reader)` with audio that arrives while it plays, such as
speech from a service. The readers, also usable on their own:

- `OggOpus` plays an Ogg Opus file (`.opus`) without decoding it.
  Discord wants frames of 20 ms, which most encoders make by default; a
  file with others is decoded. To make one that is not:

  ```sh
  ffmpeg -i song.mp3 -c:a libopus -b:a 96k -ar 48000 -ac 2 song.opus
  ```

- `Decoded` plays MP3, AAC (`.m4a`, `.aac`), FLAC, Ogg Vorbis and WAV
  files, mono or stereo, at any usual sample rate. It decodes on a thread
  of its own while the track plays, and `duration()` says how long the file
  is. A file that is played often is cheaper as Ogg Opus.
- `Metadata::read(data)` tells the title, artist, album and length a file
  names.
- `Wav` plays an uncompressed 48 kHz WAV file without that thread.
- `input::frames(iter)` plays Opus packets you already have in memory.
- `Pcm` plays interleaved stereo `f32` samples at 48 kHz.

An installed FFmpeg plays other formats and applies filters: see
[Playing through FFmpeg](voice-ffmpeg.md).

For anything else implement `OpusSource` (one 20 ms Opus packet at a
time) or `PcmSource` (interleaved 48 kHz stereo `f32` samples), and wrap
it with `Input::opus` or `Input::pcm`. Sources run on the call's mixer
every 20 ms, so they must not block: load or buffer data elsewhere and
hand out audio from memory. Implement `duration` if the length is known, and `seek` to make a source seekable;
the default refuses with `SeekError::Unsupported` (a source is never
restarted instead).

Next: [Songs from links](voice-queue.md#songs-from-links) and
[One source in many calls](voice-queue.md#one-source-in-many-calls).

## What works and what does not

| | Status |
|---|---|
| Joining, moving, leaving; resume and reconnect | Works |
| Playing Opus frames, Ogg Opus, WAV and PCM | Works |
| Playing MP3, AAC, FLAC and Ogg Vorbis files; other sample rates | Works |
| Queue with skip, shuffle and repeat; fades and crossfade; equalizer | Works |
| Playing audio files from links | Works |
| MP3 and AAC radio streams, also HLS (`.m3u8`) | Works |
| Other formats and filters | Works with [FFmpeg](voice-ffmpeg.md) installed |
| Video sites, searching for songs | No: use [Lavalink](music.md) |
| Several tracks at once, volume, pause, seek | Works (`mixer` feature) |
| End-to-end encryption (DAVE), sending | Works (protocol version 1) |
| Voice privacy codes and member verification | Works (`dave` feature) |
| Receiving and recording audio, with consent | Works (`voice-receive` feature) |
| Saving recordings to files (Ogg Opus, WAV) | Works (`receive::writer`) |
