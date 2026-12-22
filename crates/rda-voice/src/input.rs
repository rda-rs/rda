//! What a call plays: [`Input`] and the sources behind it.
//!
//! A call plays tracks; each track plays one [`Input`]. There are two
//! kinds of source:
//!
//! - [`OpusSource`]: already-encoded Opus frames (20 ms, 48 kHz, stereo),
//!   one per tick. A single Opus track at volume 1.0 is sent as it is,
//!   without decoding or encoding.
//! - [`PcmSource`] (feature `mixer`): raw samples, which the call mixes
//!   with its other tracks and encodes.
//!
//! Ready-made sources:
//!
//! - [`frames`]: Opus frames you already have in memory, from any
//!   iterator.
//! - [`OggOpus`]: an Ogg Opus file (`.opus`, as written by `opusenc` or
//!   `ffmpeg -c:a libopus`), read from memory.
//! - [`Pcm`] (feature `mixer`): interleaved stereo samples in memory.
//! - [`Wav`] (feature `mixer`): a WAV file in memory.
//! - [`Decoded`] (feature `decode`): an MP3, AAC, FLAC or Ogg Vorbis file
//!   in memory, or a WAV file at any sample rate.
//! - [`Ffmpeg`] (feature `mixer`): anything an installed FFmpeg can play,
//!   with its filters.
//! - [`Shared`]: one input that plays in many calls at once.
//!
//! [`Input::bytes`] picks the reader for a file's bytes. Implement
//! [`OpusSource`] or [`PcmSource`] for anything else, such as audio your
//! application generates.

use std::fmt;
use std::time::Duration;

#[cfg(feature = "mixer")]
mod ahead;
#[cfg(feature = "decode")]
mod decode;
#[cfg(feature = "mixer")]
mod ffmpeg;
#[cfg(all(feature = "decode", feature = "url"))]
mod hls;
#[cfg(all(feature = "decode", feature = "url"))]
mod live;
#[cfg(feature = "mixer")]
mod pcm;
#[cfg(feature = "decode")]
mod resample;
mod shared;
#[cfg(feature = "decode")]
mod tags;
#[cfg(feature = "decode")]
pub use decode::Decoded;
#[cfg(all(feature = "decode", any(test, fuzzing)))]
pub(crate) use decode::exhaust;
#[cfg(feature = "mixer")]
pub use ffmpeg::Ffmpeg;
#[cfg(all(feature = "decode", feature = "url", any(test, fuzzing)))]
pub(crate) use hls::exhaust as exhaust_hls;
#[cfg(feature = "mixer")]
pub use pcm::{Pcm, PcmSource, Wav};
pub use shared::Shared;
#[cfg(feature = "decode")]
pub use tags::Metadata;

/// Audio for a track: an Opus or a PCM source.
///
/// Make one with [`Input::opus`], [`Input::pcm`] or [`Input::bytes`], or
/// convert a ready-made source with `into()`.
///
/// # Examples
///
/// ```
/// use rda_voice::input::{self, Input};
///
/// let input: Input = input::frames(vec![[0xF8, 0xFF, 0xFE]; 3]).into();
/// assert!(input.is_opus());
/// ```
pub struct Input {
    pub(crate) kind: InputKind,
}

pub(crate) enum InputKind {
    Opus(Box<dyn OpusSource>),
    #[cfg(feature = "mixer")]
    Pcm(Box<dyn PcmSource>),
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            InputKind::Opus(_) => "opus",
            #[cfg(feature = "mixer")]
            InputKind::Pcm(_) => "pcm",
        };
        f.debug_struct("Input").field("kind", &kind).finish()
    }
}

impl Input {
    /// An input of Opus frames.
    pub fn opus(source: impl OpusSource) -> Self {
        Self {
            kind: InputKind::Opus(Box::new(source)),
        }
    }

    /// An input of PCM samples.
    #[cfg(feature = "mixer")]
    pub fn pcm(source: impl PcmSource) -> Self {
        Self {
            kind: InputKind::Pcm(Box::new(source)),
        }
    }

    /// An input that reads the audio file `data` from memory, picking the
    /// reader by the file's contents: Ogg Opus; with the `mixer` feature,
    /// WAV; with the `decode` feature, also MP3, AAC (`.m4a`, `.aac`),
    /// FLAC and Ogg Vorbis (see `Decoded`).
    ///
    /// The readers check what they read, so a broken or hostile file ends
    /// in an error. Reading its start takes a moment of CPU time; for files
    /// from users, [`Song::bytes`](crate::queue::Song::bytes) and
    /// `Input::url` do that on a blocking thread.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the format is not one of these, or the file is
    /// malformed.
    pub fn bytes(data: impl Into<Vec<u8>>) -> Result<Self, InputError> {
        let data = data.into();
        #[cfg(feature = "decode")]
        return Self::decoded(data);
        #[cfg(not(feature = "decode"))]
        Self::undecoded(data)
    }

    /// An input that plays the audio file at the link `url`: downloads it
    /// with `fetcher` into memory and reads it like
    /// [`bytes`](Self::bytes).
    ///
    /// The fetcher decides what may be opened. Its
    /// [`FetchPolicy`](rda_http::fetch::FetchPolicy) allows files on
    /// Discord by default, never opens addresses in the bot's own network,
    /// and limits the size (10 MiB) and the time. A broken file ends in an
    /// error. The link must lead to the audio file itself: a page with a
    /// player, such as a video site, is no audio file, and a radio stream
    /// never ends, so it runs into the limits: `Input::stream` plays those.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the policy forbids the link, the download
    /// fails, or the file is no audio [`bytes`](Self::bytes) can read. Its
    /// text can be shown to users.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call, link: &str) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::fetch::{FetchPolicy, Fetcher};
    /// use rda_voice::input::Input;
    ///
    /// // Make it once, for example in `main`.
    /// let fetcher = Fetcher::new(FetchPolicy::discord_cdn().max_bytes(25 * 1024 * 1024))?;
    ///
    /// call.play(Input::url(&fetcher, link).await?);
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "url")]
    pub async fn url(fetcher: &rda_http::fetch::Fetcher, url: &str) -> Result<Self, InputError> {
        let data = fetcher
            .get(url)
            .await
            .map_err(|error| InputError::new(error.to_string()))?;
        crate::queue::open(move || Self::bytes(data)).await
    }

    /// An input that plays the radio stream at the link `url` while it
    /// arrives.
    ///
    /// The fetcher decides what may be opened: name the station's host in
    /// its [`FetchPolicy`](rda_http::fetch::FetchPolicy). As for files, only
    /// `https` links on the standard port work; its size limit does not
    /// apply here, and its timeout is how long the server may be silent.
    /// The link must lead to the audio itself or to an HLS playlist
    /// (`.m3u8`), not to a page or a list of stations (`.m3u`, `.pls`).
    ///
    /// Plays MP3 and AAC (AAC-LC) streams. Of the qualities an HLS stream
    /// offers, it takes the best one that is only sound. The policy must allow
    /// every host the playlist names, often other ones than its own.
    /// HLS streams that are encrypted, or whose pieces are parts of
    /// one file, are refused; [`Ffmpeg`] plays the latter. A broken connection is made again
    /// up to three times, and a live HLS stream may miss as many pieces in a
    /// row; the track ends when that fails, or when the server
    /// ends the stream. It cannot seek, and it has no
    /// [`duration`](Self::duration). A paused track goes on a little behind
    /// the station.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the policy forbids the link, the server cannot be
    /// reached, or what it sends is no audio that can be played.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::fetch::{FetchPolicy, Fetcher};
    /// use rda_voice::input::Input;
    ///
    /// let fetcher = Fetcher::new(FetchPolicy::hosts(["radio.example.com"]))?;
    /// call.play(Input::stream(&fetcher, "https://radio.example.com/live.mp3").await?);
    /// # Ok(()) }
    /// ```
    #[cfg(all(feature = "decode", feature = "url"))]
    pub async fn stream(fetcher: &rda_http::fetch::Fetcher, url: &str) -> Result<Self, InputError> {
        live::open(fetcher, url).await.map(Self::pcm)
    }

    /// Ogg Opus and 48 kHz WAV files need no decoder thread; everything
    /// else does.
    #[cfg(feature = "decode")]
    fn decoded(data: Vec<u8>) -> Result<Self, InputError> {
        if OggOpus::is_opus(&data) {
            return OggOpus::new(data).map(Self::opus);
        }
        if data.starts_with(b"RIFF") && Wav::is_playable(&data) {
            return Wav::new(data).map(Self::pcm);
        }
        Decoded::new(data).map(Self::pcm)
    }

    #[cfg(not(feature = "decode"))]
    fn undecoded(data: Vec<u8>) -> Result<Self, InputError> {
        if data.starts_with(b"OggS") {
            return OggOpus::new(data).map(Self::opus);
        }
        #[cfg(feature = "mixer")]
        if data.starts_with(b"RIFF") {
            return Wav::new(data).map(Self::pcm);
        }
        Err(InputError::new(if cfg!(feature = "mixer") {
            "the audio is neither Ogg Opus nor WAV (MP3, AAC, FLAC and Ogg Vorbis need the \
             `decode` feature of rda-voice)"
        } else {
            "the audio is not Ogg Opus (WAV needs the `mixer` feature of rda-voice)"
        }))
    }

    /// Whether this input delivers Opus frames (and can be sent without
    /// re-encoding).
    pub fn is_opus(&self) -> bool {
        matches!(self.kind, InputKind::Opus(_))
    }

    /// How long the input plays, if it knows. Files usually do; streams and
    /// iterators do not.
    pub fn duration(&self) -> Option<Duration> {
        match &self.kind {
            InputKind::Opus(source) => source.duration(),
            #[cfg(feature = "mixer")]
            InputKind::Pcm(source) => source.duration(),
        }
    }
}

impl<I> From<Frames<I>> for Input
where
    I: Iterator + Send + 'static,
    I::Item: AsRef<[u8]>,
{
    fn from(source: Frames<I>) -> Self {
        Self::opus(source)
    }
}

impl From<OggOpus> for Input {
    fn from(source: OggOpus) -> Self {
        Self::opus(source)
    }
}

#[cfg(feature = "mixer")]
impl From<Pcm> for Input {
    fn from(source: Pcm) -> Self {
        Self::pcm(source)
    }
}

#[cfg(feature = "mixer")]
impl From<Wav> for Input {
    fn from(source: Wav) -> Self {
        Self::pcm(source)
    }
}

#[cfg(feature = "decode")]
impl From<Decoded> for Input {
    fn from(source: Decoded) -> Self {
        Self::pcm(source)
    }
}

/// Why a track could not seek.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeekError {
    /// The source cannot seek, for example a live stream. It is never
    /// restarted instead.
    Unsupported,
    /// The track has already ended.
    Ended,
    /// The source failed while seeking; the track goes on where it was.
    Failed(InputError),
}

impl fmt::Display for SeekError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("this source cannot seek"),
            Self::Ended => f.write_str("the track has already ended"),
            Self::Failed(error) => write!(f, "seeking failed: {error}"),
        }
    }
}

impl std::error::Error for SeekError {}

/// A source of 20 ms Opus frames.
///
/// The call's mixer asks for one frame every 20 ms, on its own thread,
/// so [`next_frame`](Self::next_frame) must return quickly: no blocking
/// I/O, no waiting. Fetch and buffer data elsewhere and hand out frames
/// from memory.
///
/// Frames must be Opus packets of 20 ms each, encoded at 48 kHz with two
/// channels: Discord plays each packet as one 20 ms step, so longer or
/// shorter packets play at the wrong speed.
// discord: discord-api-docs developers/topics/voice-connections.mdx,
// "Transport Encryption and Sending Voice": Opus, two channels, 48 kHz.
pub trait OpusSource: Send + 'static {
    /// Writes the next frame into `frame` (empty when called) and returns
    /// `Ok(true)`, or returns `Ok(false)` at the end of the source.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the source cannot go on (for example, a file
    /// is malformed); the track ends with that error.
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError>;

    /// Moves to `position` from the start, so that the next frame plays
    /// from there. A position past the end ends the source at its next
    /// frame.
    ///
    /// The default cannot seek.
    ///
    /// # Errors
    ///
    /// [`SeekError::Unsupported`] when the source cannot seek, or
    /// [`SeekError::Failed`] when seeking failed.
    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        let _ = position;
        Err(SeekError::Unsupported)
    }

    /// How long the source plays from its start to its end, if it knows.
    /// A queue needs it to blend songs into each other.
    ///
    /// The default does not know.
    fn duration(&self) -> Option<Duration> {
        None
    }
}

/// A source failed; the text says why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputError {
    message: String,
}

impl InputError {
    /// An error with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for InputError {}

impl OpusSource for Box<dyn OpusSource> {
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        (**self).next_frame(frame)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        (**self).seek(position)
    }

    fn duration(&self) -> Option<Duration> {
        (**self).duration()
    }
}

/// The source of [`frames`].
#[derive(Debug)]
pub struct Frames<I> {
    frames: I,
}

/// A source that plays the Opus frames of `frames` in order.
///
/// # Examples
///
/// ```
/// use rda_voice::input::{self, OpusSource};
///
/// // Three frames of Opus silence.
/// let mut source = input::frames(vec![[0xF8, 0xFF, 0xFE]; 3]);
/// let mut frame = Vec::new();
/// assert!(source.next_frame(&mut frame).unwrap());
/// assert_eq!(frame, [0xF8, 0xFF, 0xFE]);
/// ```
pub fn frames<I>(frames: I) -> Frames<I::IntoIter>
where
    I: IntoIterator,
    I::Item: AsRef<[u8]>,
    I::IntoIter: Send + 'static,
{
    Frames {
        frames: frames.into_iter(),
    }
}

impl<I> OpusSource for Frames<I>
where
    I: Iterator + Send + 'static,
    I::Item: AsRef<[u8]>,
{
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        match self.frames.next() {
            Some(next) => {
                frame.extend_from_slice(next.as_ref());
                Ok(true)
            }
            None => Ok(false),
        }
    }
}

/// An Ogg Opus file in memory, played packet by packet without decoding.
///
/// Reads the pages of the file's first logical stream (RFC 3533), skips
/// the `OpusHead` and `OpusTags` header packets (RFC 7845) and hands out
/// the audio packets. Page checksums are not verified. The file must be
/// encoded with 20 ms frames (the default of `opusenc` and of `ffmpeg`'s
/// libopus encoder).
///
/// Seeking reads the file again from the start and skips one packet per
/// 20 ms.
///
/// # Examples
///
/// ```no_run
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::{OggOpus, OpusSource};
///
/// let mut source = OggOpus::new(std::fs::read("music.opus")?)?;
/// let mut frame = Vec::new();
/// while source.next_frame(&mut frame)? {
///     // ... one 20 ms Opus packet
///     frame.clear();
/// }
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct OggOpus {
    data: Vec<u8>,
    /// Where the next page starts.
    next_page: usize,
    /// The lacing values and data start of the current page.
    segments: Vec<u8>,
    segment: usize,
    position: usize,
    serial: u32,
    /// Header packets still to skip.
    headers_left: u8,
}

impl fmt::Debug for OggOpus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OggOpus")
            .field("len", &self.data.len())
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

/// The capture pattern every Ogg page starts with.
const CAPTURE: &[u8; 4] = b"OggS";
/// The fixed part of a page header.
const PAGE_HEADER_LEN: usize = 27;

impl OggOpus {
    /// Whether `data` is an Ogg file whose first stream is Opus, and not
    /// Vorbis or FLAC.
    #[cfg(feature = "decode")]
    fn is_opus(data: &[u8]) -> bool {
        // The first page holds only the header packet, right after the
        // page's segment table.
        data.starts_with(CAPTURE)
            && data.get(PAGE_HEADER_LEN - 1).is_some_and(|segments| {
                data[PAGE_HEADER_LEN..]
                    .get(usize::from(*segments)..)
                    .is_some_and(|body| body.starts_with(b"OpusHead"))
            })
    }

    /// Reads the Ogg Opus file `data`.
    ///
    /// # Errors
    ///
    /// [`InputError`] when `data` does not start with an Ogg page whose
    /// first packet is an `OpusHead` header.
    pub fn new(data: impl Into<Vec<u8>>) -> Result<Self, InputError> {
        let data = data.into();
        let serial = match data.get(..PAGE_HEADER_LEN) {
            Some(header) if header.starts_with(CAPTURE) => {
                u32::from_le_bytes([header[14], header[15], header[16], header[17]])
            }
            _ => return Err(InputError::new("the data is not an Ogg file")),
        };
        let mut reader = Self {
            data,
            next_page: 0,
            segments: Vec::new(),
            segment: 0,
            position: 0,
            serial,
            headers_left: 2,
        };
        let mut head = Vec::new();
        if !reader.packet(&mut head)? || !head.starts_with(b"OpusHead") {
            return Err(InputError::new("the Ogg file does not contain Opus audio"));
        }
        reader.headers_left = 1;
        Ok(reader)
    }

    /// Moves to the next page of the stream; `false` at the end.
    fn next_page(&mut self) -> Result<bool, InputError> {
        loop {
            let start = self.next_page;
            let Some(header) = self.data.get(start..start + PAGE_HEADER_LEN) else {
                return Ok(false);
            };
            if !header.starts_with(CAPTURE) {
                return Err(InputError::new("the Ogg file is malformed"));
            }
            let serial = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
            let count = usize::from(header[26]);
            let table = start + PAGE_HEADER_LEN;
            let Some(lacing) = self.data.get(table..table + count) else {
                return Err(InputError::new("the Ogg file is cut off"));
            };
            let body: usize = lacing.iter().map(|value| usize::from(*value)).sum();
            if self.data.len() < table + count + body {
                return Err(InputError::new("the Ogg file is cut off"));
            }
            self.segments.clear();
            self.segments.extend_from_slice(lacing);
            self.segment = 0;
            self.position = table + count;
            self.next_page = table + count + body;
            // Pages of other logical streams (multiplexed files) are skipped.
            if serial == self.serial {
                return Ok(true);
            }
        }
    }

    /// Reads the next packet into `packet`; `false` at the end.
    fn packet(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        loop {
            while self.segment >= self.segments.len() {
                if !self.next_page()? {
                    // A packet cut off by the end of the file is dropped.
                    packet.clear();
                    return Ok(false);
                }
            }
            let length = usize::from(self.segments[self.segment]);
            self.segment += 1;
            packet.extend_from_slice(&self.data[self.position..self.position + length]);
            self.position += length;
            // A lacing value below 255 ends the packet.
            if length < 255 {
                return Ok(true);
            }
        }
    }
}

impl OggOpus {
    /// The page headers of this stream, without the audio.
    fn pages(&self) -> impl Iterator<Item = &[u8]> {
        let mut at = 0;
        std::iter::from_fn(move || {
            let header = self.data.get(at..at + PAGE_HEADER_LEN)?;
            let segments = usize::from(header[PAGE_HEADER_LEN - 1]);
            let lacing = self.data.get(at + PAGE_HEADER_LEN..)?.get(..segments)?;
            let body: usize = lacing.iter().map(|value| usize::from(*value)).sum();
            at += PAGE_HEADER_LEN + segments + body;
            header.starts_with(CAPTURE).then_some(header)
        })
        .filter(|header| header[14..18] == self.serial.to_le_bytes())
    }
}

impl OpusSource for OggOpus {
    /// From the position the last page states.
    // RFC 7845, sections 4 and 5.1: the granule position counts samples at
    // 48 kHz, including the pre-skip the first packet (`OpusHead`) names.
    fn duration(&self) -> Option<Duration> {
        let end = self
            .pages()
            .filter_map(|header| Some(u64::from_le_bytes(header[6..14].try_into().ok()?)))
            .filter(|position| *position != u64::MAX)
            .last()?;
        let head = PAGE_HEADER_LEN + usize::from(*self.data.get(PAGE_HEADER_LEN - 1)?);
        let skip = self.data.get(head + 10..head + 12)?;
        let samples = end.checked_sub(u64::from(u16::from_le_bytes([skip[0], skip[1]])))?;
        let nanoseconds = u128::from(samples) * 1_000_000_000 / 48_000;
        (samples > 0).then(|| Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX)))
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        // discord: voice-connections.mdx, "Transport Encryption and
        // Sending Voice": one packet is 20 ms of audio.
        let skip = position.as_millis() / 20;
        self.next_page = 0;
        self.segments.clear();
        self.segment = 0;
        self.position = 0;
        self.headers_left = 2;
        let mut frame = Vec::new();
        for _ in 0..skip {
            frame.clear();
            if !self.next_frame(&mut frame).map_err(SeekError::Failed)? {
                break;
            }
        }
        Ok(())
    }

    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        loop {
            if !self.packet(frame)? {
                return Ok(false);
            }
            if self.headers_left == 0 {
                if frame.is_empty() {
                    continue;
                }
                return Ok(true);
            }
            self.headers_left -= 1;
            frame.clear();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An Ogg Opus file whose audio packets are `frames`.
    pub(crate) fn ogg(frames: &[Vec<u8>]) -> Vec<u8> {
        let packets: Vec<&[u8]> = frames.iter().map(Vec::as_slice).collect();
        let mut file = page(1, &[b"OpusHead\x01\x02", b"OpusTags"], false);
        file.extend(page(1, &packets, false));
        file
    }

    /// An Ogg page of stream `serial` holding `packets`; the last packet
    /// continues on the next page when `open` is set.
    fn page(serial: u32, packets: &[&[u8]], open: bool) -> Vec<u8> {
        let mut lacing = Vec::new();
        let mut body = Vec::new();
        for (index, packet) in packets.iter().enumerate() {
            body.extend_from_slice(packet);
            let mut left = packet.len();
            while left >= 255 {
                lacing.push(255);
                left -= 255;
            }
            if !(open && index == packets.len() - 1) {
                lacing.push(u8::try_from(left).unwrap());
            }
        }
        let mut page = b"OggS\0\0".to_vec();
        page.extend_from_slice(&[0; 8]);
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&[0; 8]);
        page.push(u8::try_from(lacing.len()).unwrap());
        page.extend_from_slice(&lacing);
        page.extend_from_slice(&body);
        page
    }

    fn collect(mut source: impl OpusSource) -> Result<Vec<Vec<u8>>, InputError> {
        let mut frames = Vec::new();
        let mut frame = Vec::new();
        while source.next_frame(&mut frame)? {
            frames.push(std::mem::take(&mut frame));
        }
        Ok(frames)
    }

    #[test]
    fn plays_iterators_frame_by_frame() {
        let frames = collect(frames(vec![vec![1, 2], vec![3]])).unwrap();
        assert_eq!(frames, [vec![1, 2], vec![3]]);
    }

    #[test]
    fn reads_the_audio_packets_of_an_ogg_opus_file() {
        let long = vec![7; 600];
        let mut file = page(1, &[b"OpusHead\x01\x02"], false);
        file.extend(page(1, &[b"OpusTags"], false));
        file.extend(page(1, &[&[1, 2, 3], &long[..255]], true));
        // Another stream's page in between is skipped.
        file.extend(page(2, &[&[9, 9]], false));
        // The rest of the long packet, then a short one.
        let mut rest = page(1, &[&long[255..], &[4]], false);
        rest[5] = 1; // header type: continued packet
        file.extend(rest);

        let frames = collect(OggOpus::new(file).unwrap()).unwrap();
        assert_eq!(frames, [vec![1, 2, 3], long, vec![4]]);
    }

    #[test]
    fn seeks_ogg_opus_by_packets_and_refuses_for_iterators() {
        let mut file = page(1, &[b"OpusHead\x01\x02", b"OpusTags"], false);
        file.extend(page(1, &[&[1], &[2], &[3]], false));
        let mut source = OggOpus::new(file).unwrap();
        let mut frame = Vec::new();
        assert!(source.next_frame(&mut frame).unwrap());
        source.seek(Duration::from_millis(40)).unwrap();
        frame.clear();
        assert!(source.next_frame(&mut frame).unwrap());
        assert_eq!(frame, [3]);
        source.seek(Duration::from_secs(10)).unwrap();
        assert!(!source.next_frame(&mut Vec::new()).unwrap());
        source.seek(Duration::ZERO).unwrap();
        assert_eq!(collect(source).unwrap(), [vec![1], vec![2], vec![3]]);

        let mut iterator = frames(vec![vec![1]]);
        assert_eq!(iterator.seek(Duration::ZERO), Err(SeekError::Unsupported));
    }

    #[test]
    fn picks_the_reader_from_the_first_bytes() {
        let file = page(1, &[b"OpusHead\x01\x02", b"OpusTags"], false);
        assert!(Input::bytes(file).unwrap().is_opus());
        let error = Input::bytes(b"ID3\x04 an mp3 file".to_vec()).unwrap_err();
        assert!(error.to_string().contains("Ogg Opus"), "{error}");
    }

    #[test]
    fn refuses_files_that_are_not_ogg_opus() {
        assert!(OggOpus::new(b"RIFF....".to_vec()).is_err());
        assert!(OggOpus::new(page(1, &[b"OpusTags"], false)).is_err());
        let mut cut = page(1, &[b"OpusHead"], false);
        cut.extend(&page(1, &[&[1; 40]], false)[..50]);
        let error = collect(OggOpus::new(cut).unwrap()).unwrap_err();
        assert!(error.to_string().contains("cut off"));
    }
}
