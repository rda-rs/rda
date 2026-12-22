# Receive and record voice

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
use rda::http::api::MessageCreateRequest;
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

## Saving recordings to files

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
