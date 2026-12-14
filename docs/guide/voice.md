# Voice without Lavalink

The `rda-voice` crate connects the bot to voice channels itself, without a
Lavalink server. It is at an early stage: it plays audio that is already
encoded as Opus. It speaks Discord's end-to-end encryption (DAVE), which
Discord requires in voice channels. Read
[What works and what does not](#what-works-and-what-does-not) before you
build on it. For music bots that need decoding, mixing or search,
[Lavalink](music.md) is the way to go today.

`rda-voice` is not released on crates.io yet; depend on it from the
repository.

## Connecting the voice manager

`Voice` is the voice manager. It keeps one `Call` per guild. Give it to the
client builder as the voice backend; the client then hands it the bot's
voice events (before any handler queue, so joining in a busy guild does not
wait behind other events) and lets it send voice states on the right
shard:

```rust
use std::sync::Arc;

use rda::prelude::*;
use rda_voice::Voice;

let voice = Voice::new();
let client = Client::builder(token)
    .voice_connector(Arc::new(voice.clone()))
    .state(voice)
    .build()?;
```

`voice_connector` also adds the `GUILD_VOICE_STATES` intent.

## Joining and playing

```rust
use rda_voice::input::OggOpus;
use rda_voice::Voice;

/// Plays the intro in a voice channel
#[command(guild_only)]
async fn intro(
    ctx: Ctx,
    State(voice): State<Voice>,
    #[option(desc = "The voice channel")] channel: ChannelId,
) -> Result {
    let guild = ctx.guild_id()?;
    ctx.defer().await?;
    let call = voice.join(guild, channel).await?;
    call.play_opus(OggOpus::new(std::fs::read("intro.opus")?)?);
    ctx.reply("Playing the intro.").await?;
    Ok(())
}
```

- `join` sends the voice state and returns once the voice connection is
  ready, in an end-to-end encrypted call once the bot has its key (see
  [End-to-end encryption](#end-to-end-encryption-dave)). It fails after the join timeout (10 seconds, see
  `Voice::builder().join_timeout(..)`) when Discord does not answer, for
  example because the bot may not connect to the channel or the channel
  is full, and the bot leaves again.
- Calling `join` again in the same guild moves the call to the new
  channel.
- The bot joins deafened: `rda-voice` does not receive audio.
- `call.play_opus(source)` replaces what plays now. `pause`, `resume` and
  `stop` control it; `leave` (or `voice.leave(guild)`) ends the call.
- `call.events()` reports `Connected`, `Reconnecting`, `Disconnected`
  with a reason, and `TrackEnd`. `call.stats()` counts the frames sent,
  dropped because the sender ran late, and dropped by the socket or
  because they could not be end-to-end encrypted yet.

## Audio sources

A source implements `OpusSource`: it hands out one Opus packet of 20 ms
(48 kHz, stereo) at a time. Two come with the crate:

- `input::frames(iter)` plays packets you already have in memory.
- `OggOpus` plays an Ogg Opus file (`.opus`) from memory without decoding
  it. Encode files with 20 ms frames, the default of `opusenc` and of
  `ffmpeg -c:a libopus`:

  ```sh
  ffmpeg -i song.mp3 -c:a libopus -b:a 96k -ar 48000 -ac 2 song.opus
  ```

`next_frame` runs on the call's sender every 20 ms, so it must not block:
load or buffer data elsewhere and hand out frames from memory.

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
- Audio is paced on absolute 20 ms deadlines. When playback ends, stops
  or pauses, five frames of silence are sent so the listeners' decoders do
  not blend the next sound into the last.

## End-to-end encryption (DAVE)

Since March 1st, 2026 Discord supports only end-to-end encrypted calls in
voice channels, DMs, group DMs and Go Live streams. The encryption is
Discord's DAVE protocol: the members of a call form an MLS group, and
every sender encrypts each audio frame with its own key derived from the
group, so the voice server forwards frames it cannot read.

`rda-voice` implements DAVE protocol version 1 behind its `dave` feature,
which is on by default:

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

The DAVE implementation adds a pure-Rust MLS stack to the build. Without
the `dave` feature (`default-features = false`) the bot announces no DAVE
support, so channels that require it refuse the connection with close
code 4017: `join` fails with `DisconnectReason::DaveRequired` and the bot
leaves the channel.

## What works and what does not

| | Status |
|---|---|
| Joining, moving, leaving; resume and reconnect | Works |
| Playing Opus frames and Ogg Opus files | Works |
| End-to-end encryption (DAVE), sending | Works (protocol version 1) |
| Voice privacy codes and member verification | Not yet |
| Encoding (MP3, WAV, PCM to Opus) and decoding | Not yet: sources must be Opus |
| Receiving and recording audio | Not yet |
| Mixing several sources, volume | Not yet |
