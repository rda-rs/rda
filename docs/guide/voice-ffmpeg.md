# Playing through FFmpeg

[The voice client](voice.md) (feature `voice`) plays the usual audio files by
itself. For everything else
there is [FFmpeg](https://ffmpeg.org): other formats, the sound of videos,
devices, and filters that change the speed or even out the loudness. It is a
program of its own, which you install on the machine the bot runs on.

```rust
# let call: rda::voice::Call = any();
use rda::voice::input::Ffmpeg;

let ffmpeg = Ffmpeg::new().filter("loudnorm");
call.play(ffmpeg.open_file("songs/ode.wma").await?);
```

An `Ffmpeg` value holds the settings; make one and use it for many tracks.

| Method | Plays |
|---|---|
| `open_file(path)` | A file on disk |
| `open_bytes(data)` | A file in memory, such as a user's upload |
| `open_reader(reader)` | What another program writes |
| `open(input)` | Anything that can stand behind `-i`: a link, a device |

The track seeks (except with `open_reader`), pauses and mixes like any other,
and its FFmpeg process ends with it.

## Filters and arguments

```rust
# let call: rda::voice::Call = any();
use rda::voice::input::Ffmpeg;

let ffmpeg = Ffmpeg::new()
    .filter("atempo=1.25")                 // a quarter faster
    .filter("aecho=0.8:0.9:500:0.3")       // then an echo
    .input_args(["-t", "30"]);             // only the first 30 seconds
call.play(ffmpeg.open_file("songs/ode.mp3").await?);
```

`input_args` stand before `-i`, `output_args` after it. For a station or a
microphone add `.live()`, so that seeking is refused, and `.program(path)` if
FFmpeg is not in the `PATH`.

## In the queue

```rust
# let call: rda::voice::Call = any();
use rda::voice::Song;
use rda::voice::input::Ffmpeg;

call.queue().push(Song::new("Ode to Joy", || async {
    Ffmpeg::new().open_file("songs/ode.wma").await
}));
```

FFmpeg starts shortly before the song plays. Add
`.with_duration(..)` if you know the length and want songs to blend.

## What users may choose

Never give `open` or `open_file` something a user typed: FFmpeg opens every
file and address the bot can reach. Download users' links with a `Fetcher`
(see [Songs from links](voice-queue.md#songs-from-links)) and use
`open_bytes`, which lets FFmpeg read that file and nothing else.
