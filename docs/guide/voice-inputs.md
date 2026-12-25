# Audio inputs

You need this page to play something other than a small file with
[voice](voice.md).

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
