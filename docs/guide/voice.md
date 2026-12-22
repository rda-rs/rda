# Voice without Lavalink

The `voice` feature of `rda` connects the bot to voice channels itself,
without a Lavalink server. It plays Opus, Ogg Opus, WAV and raw PCM audio, mixes
several tracks with their own volume, and speaks Discord's end-to-end
encryption (DAVE), which Discord requires in voice channels. Read
[What works and what does not](#what-works-and-what-does-not) before you
build on it. For music bots that need MP3/AAC decoding or search,
[Lavalink](music.md) is the way to go today.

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
  [End-to-end encryption](#end-to-end-encryption-dave)). It fails after the join timeout (10 seconds, see
  `Voice::builder().join_timeout(..)`) when Discord does not answer, for
  example because the bot may not connect to the channel or the channel
  is full, and the bot leaves again.
- Calling `join` again in the same guild moves the call to the new
  channel.
- The bot joins deafened, unless the voice manager receives audio (see
  [Receiving and recording](#receiving-and-recording)).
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
- `call.pause()`, `call.resume()` and `call.stop()` act on all tracks.
- A single Opus track at volume 1.0 is sent as it is, without decoding:
  the cheapest way to play. Anything else is decoded, mixed, clipped and
  encoded again with libopus. Mixing needs the `mixer` feature (on by
  default), which builds libopus from source: the build needs CMake and
  a C compiler (on Windows, Visual Studio's C++ tools). Without the
  feature, only Opus input plays, one track at a time, and the volume is
  ignored.

## Commands for both backends

`rda::playback::PlaybackControl` is the playback control a voice
`TrackHandle` and a Lavalink `Player` share: `pause()`, `resume()`,
`stop()`, `seek(position)`, `set_volume(percent)` and `state()`. Write a
command once against it and it works with either backend, for example
when a bot moves from its own voice client to Lavalink:

```rust
use rda::playback::PlaybackControl;

/// Pauses what plays, or resumes it.
async fn toggle_pause<P: PlaybackControl>(player: &P) -> Result<&'static str, P::Error> {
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

- On a `TrackHandle` the commands act on that one track (the call's other
  tracks go on) and never wait: the change takes effect at the next 20 ms
  frame. Only `seek` fails, with `SeekError` (the input cannot seek, or
  the track ended).
- The volume is a percentage here: 100 is unchanged (gain 1.0), 50 half,
  up to 1000 (gain 10.0); higher values are lowered to 1000.
- `state()` gives `paused`, `position` and `volume`, or `None` once the
  track ended.
- Starting tracks, inputs, mixing and the call itself stay on the voice
  client's own types; the trait has no call-wide seek because a call
  mixes tracks with their own positions.

## Audio inputs

`Input::bytes(data)` reads a file from memory and picks the reader by its
first bytes. The readers, also usable on their own:

- `OggOpus` plays an Ogg Opus file (`.opus`) without decoding it.
  Encode files with 20 ms frames, the default of `opusenc` and of
  `ffmpeg -c:a libopus`:

  ```sh
  ffmpeg -i song.mp3 -c:a libopus -b:a 96k -ar 48000 -ac 2 song.opus
  ```

- `Decoded` plays MP3, AAC (`.m4a`, `.aac`), FLAC, Ogg Vorbis and WAV
  files, mono or stereo, at any usual sample rate. It decodes on a thread
  of its own while the track plays, and `duration()` says how long the file
  is. A file that is played often is cheaper as Ogg Opus.
- `Wav` plays an uncompressed 48 kHz WAV file without that thread.
- `input::frames(iter)` plays Opus packets you already have in memory.
- `Pcm` plays interleaved stereo `f32` samples at 48 kHz.

For anything else implement `OpusSource` (one 20 ms Opus packet at a
time) or `PcmSource` (interleaved 48 kHz stereo `f32` samples), and wrap
it with `Input::opus` or `Input::pcm`. Sources run on the call's mixer
every 20 ms, so they must not block: load or buffer data elsewhere and
hand out audio from memory. Implement `seek` to make a source seekable;
the default refuses with `SeekError::Unsupported` (a source is never
restarted instead).

Only pass trusted files: the readers check their input, but they are not
meant for files uploaded by users.

## Connection behaviour

- The connection uses voice gateway version 8: it heartbeats with
  `seq_ack` and resumes after a dropped connection or a voice server
  crash without interrupting playback.
- A move to another channel, a new voice server, or a new main gateway
  session gets a fresh voice session automatically.
- When the bot is disconnected from the channel, or the channel is
  deleted, the call ends with `DisconnectReason::Kicked` or
  `CallTerminated`. After a rate limit disconnect (`RateLimited`) the call
  ends too; joining again is up to you.
- Packets are encrypted with AES-256-GCM when the voice server offers it,
  otherwise with XChaCha20-Poly1305. In end-to-end encrypted calls this
  transport encryption wraps the end-to-end encrypted frame.
- The calls' audio runs on a few mixer threads of the voice manager,
  paced on absolute 20 ms deadlines with timers independent of your
  async runtime, so a busy runtime does not make the audio stutter. A
  thread takes 16 calls before another starts, up to one thread per CPU
  core (`Voice::builder().calls_per_mixer_thread(n)` changes the 16). A frame more than 40 ms late
  is dropped (`call.stats().frames_late`) rather than played late. When
  playback ends, stops or pauses, five frames of silence are sent so the
  listeners' decoders do not blend the next sound into the last.

## End-to-end encryption (DAVE)

Since March 1st, 2026 Discord supports only end-to-end encrypted calls in
voice channels, DMs, group DMs and Go Live streams. The encryption is
Discord's DAVE protocol: the members of a call form an MLS group, and
every sender encrypts each audio frame with its own key derived from the
group, so the voice server forwards frames it cannot read.

`rda::voice` implements DAVE protocol version 1; the `voice` feature
always includes it:

- The bot announces DAVE support when it connects. The voice server
  then either starts the call end-to-end encrypted, or without it when
  the channel does not use DAVE (stage channels are not in Discord's
  list of E2EE calls; the bot handles both).
- The bot joins the call's MLS group: it sends a key package, is added by
  the other members (or commits the group itself), and switches keys at
  the moments the voice server sets, also when members join or leave.
  When a group change cannot be applied, it asks the voice server to add
  it again.
- `join` returns once audio can be sent encrypted. A bot alone in the
  call gets a key only when someone joins; `join` then returns after
  about two seconds. Audio is never sent unencrypted into an end-to-end
  encrypted call: a frame without a key (alone in the call, or while the
  bot is re-added to the group) is dropped and counted in
  `call.stats().frames_dropped`.
- When the call is downgraded (a member without DAVE support joins
  during Discord's transition), the bot sends unencrypted frames from the
  moment the voice server switches, and encrypts again after an upgrade.

Members can check the encryption the same way they check other members:

- `call.voice_privacy_code()` is the call's 30-digit voice privacy code,
  the same for every member; it changes when someone joins or leaves,
  and is `None` while the call is not end-to-end encrypted.
- `call.verification_code(user).await` is the 45-digit verification
  code of the bot and that member. A member who verifies the bot
  compares it with the code their client shows. The bot uses a new
  identity key each time it joins a call's group, so the code changes
  after a reconnect.

The DAVE implementation adds a pure-Rust MLS stack to the build. Without
the `dave` feature (`default-features = false`) the bot announces no DAVE
support, so channels that require it refuse the connection with close
code 4017: `join` fails with `DisconnectReason::DaveRequired` and the bot
leaves the channel.

## Receiving and recording

Receiving is off by default: the bot joins deafened and Discord sends it
no audio. Turn on the `voice-receive` feature of `rda` and build the
manager with `receive()`:

```rust
# use rda::voice::Voice;
let client = Client::from_env()?
    .voice(Voice::builder().receive().build())
    .build()?;
```

The bot then joins undeafened. Calls report `CallEvent::SpeakingStart`
and `SpeakingEnd` when a member starts and stops sending audio, and
`ClientDisconnect` when one leaves, without touching anyone's audio.

The audio itself is only reachable through a `Recording`, and a
recording only starts with a `Consent`:

```rust
# let (http, channel_id, call): (Http, ChannelId, rda::voice::Call) = any();
use rda_http::api::MessageCreateRequest;
use rda::voice::receive::{Consent, Recording};

let consent = Consent::announced("This channel is being recorded.", move |notice| {
    let http = http.clone();
    let body = MessageCreateRequest::new().content(notice);
    async move { http.api().create_message(channel_id, body).await.map(drop) }
});
let mut recording = Recording::start(&call, consent).await?;
while let Some(frame) = recording.next().await {
    // frame.user, frame.pcm (48 kHz stereo f32), frame.opus
}
```

- `Consent::announced(notice, announce)` posts the notice first (your
  closure does the posting; if it fails, nothing is recorded). The users
  in the call once it is posted are recorded. Users who join later are
  not, until `recording.announce_again()` posts the notice again; a
  user who leaves needs a new notice too.
- `Consent::per_user(users)` records only these users, who agreed.
- `Consent::externally_obtained()` records everyone: you obtained the
  consent outside the bot. It is logged as a warning.

Frames of users without consent never reach the recording. While every
running recording is limited to certain users, the bot asks the voice
server to send only their audio, so the others' audio never reaches the
bot at all; their `SpeakingStart` events pause until the recordings end.
Received
packets are decrypted (transport encryption, then DAVE), put in order in
a 60 ms jitter buffer, and decoded; a lost packet becomes a frame of
loss concealment (`frame.is_concealed()`). When end-to-end encrypted
frames keep failing to decrypt outside a key change, the bot rejoins the
MLS group by itself.

### Saving recordings to files

The `receive::writer` module turns frames into files, one per user:

```rust
# let mut recording: rda::voice::receive::Recording = any();
use std::fs::File;
use std::io::BufWriter;
use rda::voice::receive::writer::{OggOpusWriter, PerUser};

let mut files = PerUser::new(|user| {
    OggOpusWriter::new(BufWriter::new(File::create(format!("{user}.ogg"))?))
});
while let Some(frame) = recording.next().await {
    files.write_frame(&frame)?;
}
let saved = files.finish()?; // the finished files, by user
```

- `OggOpusWriter` stores the received Opus frames as they are (no
  re-encoding, about 8 KiB per second of speech).
- `WavWriter` stores the decoded audio as 16-bit stereo 48 kHz PCM
  (about 188 KiB per second, at most 4 GiB per file); it needs a
  seekable sink, such as a file, to set the sizes in the header at the
  end.
- Pauses in a user's speech are written as silence, so each file plays
  in real time from that user's first frame (pauses over ten minutes and
  rejoins are not filled). Files of different users start at different
  moments.
- Call `finish()`: it completes the files. `finish_user(user)` closes one
  user's file, for example when they leave.
- `FrameWriter` is the trait behind the writers, for your own formats.

Recordings are personal data. Tell the members, store only what you
need for as long as you need it, delete it on request, and follow
Discord's Developer Policy, which forbids recording users without their
knowledge.

## What works and what does not

| | Status |
|---|---|
| Joining, moving, leaving; resume and reconnect | Works |
| Playing Opus frames, Ogg Opus, WAV and PCM | Works |
| Playing MP3, AAC, FLAC and Ogg Vorbis files; other sample rates | Works |
| Playing from a URL | Not yet: download the file first |
| Several tracks at once, volume, pause, seek | Works (`mixer` feature) |
| End-to-end encryption (DAVE), sending | Works (protocol version 1) |
| Voice privacy codes and member verification | Works (`dave` feature) |
| Receiving and recording audio, with consent | Works (`voice-receive` feature) |
| Saving recordings to files (Ogg Opus, WAV) | Works (`receive::writer`) |
