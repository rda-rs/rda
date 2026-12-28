//! Ogg Opus: files in memory, files on disk and audio that arrives while it
//! plays.

use std::collections::VecDeque;
use std::fmt;
use std::io::{BufReader, Cursor, ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
#[cfg(feature = "mixer")]
use std::sync::Arc;
use std::time::Duration;

use super::ahead::{Ahead, Produce};
use super::{Input, InputError, OpusSource, SeekError};
#[cfg(feature = "mixer")]
use super::{PcmSource, pcm::CHANNELS};
#[cfg(feature = "mixer")]
use crate::codec::{Decoder, FRAME_LEN, MAX_PACKET_LEN};

/// The capture pattern every Ogg page starts with.
const CAPTURE: &[u8; 4] = b"OggS";
/// The fixed part of a page header.
const PAGE_HEADER_LEN: usize = 27;
/// The first page of an Ogg Opus file up to the end of `OpusHead`'s name:
/// enough for [`is_opus`].
pub(super) const START_LEN: usize = PAGE_HEADER_LEN + 1 + 8;
/// More than the longest page: the end of a file with this length holds a
/// whole page header.
// RFC 3533, section 6: at most 255 segments of 255 bytes.
const END_LEN: u64 = 128 * 1024;
/// The packets looked at to tell how long a file's packets are.
const LOOKED_AT: usize = 3;
/// Samples per channel, at 48 kHz, of the packets Discord wants: 20 ms.
const PACKET_SAMPLES: usize = 960;

/// Whether `data` is the start of an Ogg file whose first stream is Opus, and
/// not Vorbis or FLAC.
pub(super) fn is_opus(data: &[u8]) -> bool {
    // The first page holds only the header packet, right after the page's
    // segment table.
    data.starts_with(CAPTURE)
        && data.get(PAGE_HEADER_LEN - 1).is_some_and(|segments| {
            data[PAGE_HEADER_LEN..]
                .get(usize::from(*segments)..)
                .is_some_and(|body| body.starts_with(b"OpusHead"))
        })
}

/// Reads until `buffer` is full or the input ends; returns how much it read.
pub(super) fn fill(input: &mut impl Read, buffer: &mut [u8]) -> Result<usize, InputError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(InputError::new(format!("cannot read the audio: {error}")));
            }
        }
    }
    Ok(filled)
}

/// Samples per channel, at 48 kHz, of an Opus packet; `None` when it is no
/// valid one.
// RFC 6716, sections 3.1 and 3.2: the first five bits of the first byte tell
// the length of a frame, the last two how many frames there are; for 3, the
// second byte has the number in its last six bits.
fn samples(packet: &[u8]) -> Option<usize> {
    let first = *packet.first()?;
    let config = usize::from(first >> 3);
    let frame = match config {
        0..12 => [480, 960, 1_920, 2_880][config % 4],
        12..16 => [480, 960][config % 2],
        _ => [120, 240, 480, 960][config % 4],
    };
    let frames = match first & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => usize::from(packet.get(1)? & 63),
    };
    // At most 120 ms.
    (1..=5_760)
        .contains(&(frame * frames))
        .then_some(frame * frames)
}

/// Whether a file that starts with `packets` can be sent as it is, one packet
/// per 20 ms. Its last packet may be shorter.
fn is_regular(packets: &[Vec<u8>]) -> bool {
    packets.iter().enumerate().all(|(index, packet)| {
        let last = index + 1 == packets.len();
        // A broken packet says nothing.
        samples(packet)
            .is_none_or(|samples| samples == PACKET_SAMPLES || last && samples < PACKET_SAMPLES)
    })
}

fn irregular() -> InputError {
    InputError::new(if cfg!(feature = "mixer") {
        "the packets of the Ogg Opus file are not 20 ms long, so it has to be decoded: play it \
         with `Input::from` or `Input::bytes`"
    } else {
        "the packets of the Ogg Opus file are not 20 ms long; playing it needs the `mixer` \
         feature of rda-voice, or encode it with 20 ms frames"
    })
}

/// The time that `samples` at 48 kHz take.
fn time(samples: u64) -> Duration {
    let nanoseconds = u128::from(samples) * 1_000_000_000 / 48_000;
    Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX))
}

/// What [`Packets::next_page`] found.
enum Page {
    /// Another page of the stream.
    Same,
    /// The first page of the Opus stream that follows it.
    NewStream,
    End,
}

/// The bit of a page's header type that marks the first page of a stream.
// RFC 3533, section 6.
const FIRST_PAGE: u8 = 2;

/// The audio packets of an Ogg Opus file: of its first logical stream, and of
/// the Opus streams that come after it, as live stations send one for each
/// title.
// RFC 3533 (pages; section 4, "chained" streams) and RFC 7845 (the two header
// packets).
#[derive(Clone)]
struct Packets<R> {
    input: R,
    /// The number of the logical stream, from its first page.
    serial: Option<u32>,
    /// Whether the first pages of the streams that play side by side are
    /// over: another first page starts what comes after them.
    started: bool,
    /// Whether the stream is over and the next Opus stream is looked for.
    looking: bool,
    /// The lacing values of the current page, and its data.
    segments: Vec<u8>,
    segment: usize,
    body: Vec<u8>,
    position: usize,
    /// Header packets still to skip.
    headers_left: u8,
    /// Samples to leave out at the start, which positions count.
    pre_skip: Option<u16>,
}

impl<R: Read> Packets<R> {
    /// Reads the header at the start of `input`.
    fn open(input: R) -> Result<Self, InputError> {
        let mut packets = Self {
            input,
            serial: None,
            started: false,
            looking: false,
            segments: Vec::new(),
            segment: 0,
            body: Vec::new(),
            position: 0,
            headers_left: 1,
            pre_skip: None,
        };
        let mut head = Vec::new();
        if !packets.packet(&mut head)? || !head.starts_with(b"OpusHead") {
            return Err(InputError::new("the Ogg file does not contain Opus audio"));
        }
        // RFC 7845, section 5.1.
        packets.pre_skip = head
            .get(10..12)
            .map(|skip| u16::from_le_bytes([skip[0], skip[1]]));
        Ok(packets)
    }

    /// Moves to the next page of the stream, or of the one after it.
    fn next_page(&mut self) -> Result<Page, InputError> {
        loop {
            let mut header = [0; PAGE_HEADER_LEN];
            let read = fill(&mut self.input, &mut header)?;
            let whole = read == PAGE_HEADER_LEN;
            if self.serial.is_none() && !(whole && header.starts_with(CAPTURE)) {
                return Err(InputError::new("the data is not an Ogg file"));
            }
            if !whole {
                return Ok(Page::End);
            }
            if !header.starts_with(CAPTURE) {
                return Err(InputError::new("the Ogg file is malformed"));
            }
            let serial = u32::from_le_bytes([header[14], header[15], header[16], header[17]]);
            self.segments
                .resize(usize::from(header[PAGE_HEADER_LEN - 1]), 0);
            self.segment = self.segments.len();
            let table = fill(&mut self.input, &mut self.segments)?;
            let length: usize = self.segments.iter().map(|value| usize::from(*value)).sum();
            self.body.resize(length, 0);
            if table < self.segments.len() || fill(&mut self.input, &mut self.body)? < length {
                return Err(InputError::new("the Ogg file is cut off"));
            }
            // RFC 3533, section 4: streams that play side by side have their
            // first pages before all others, so one that comes later starts
            // the next part. A file may repeat a number that was used before,
            // though it should not.
            let first = header[5] & FIRST_PAGE != 0;
            if first && self.started {
                self.started = false;
                self.looking = true;
            } else if !first {
                self.started = true;
            }
            if self.looking {
                if !(first && self.body.starts_with(b"OpusHead")) {
                    continue;
                }
                self.looking = false;
                self.serial = Some(serial);
                self.segment = 0;
                self.position = 0;
                return Ok(Page::NewStream);
            }
            // Pages of other logical streams (multiplexed files) are skipped.
            if serial == *self.serial.get_or_insert(serial) {
                self.segment = 0;
                self.position = 0;
                return Ok(Page::Same);
            }
        }
    }

    /// Reads the next packet into `packet`; `false` at the end.
    fn packet(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        loop {
            while self.segment >= self.segments.len() {
                match self.next_page()? {
                    Page::Same => {}
                    // A packet cut off by the end of the stream is dropped.
                    Page::NewStream => {
                        packet.clear();
                        self.headers_left = 2;
                    }
                    Page::End => {
                        packet.clear();
                        return Ok(false);
                    }
                }
            }
            let length = usize::from(self.segments[self.segment]);
            self.segment += 1;
            packet.extend_from_slice(&self.body[self.position..self.position + length]);
            self.position += length;
            // A lacing value below 255 ends the packet.
            if length < 255 {
                return Ok(true);
            }
        }
    }

    /// Reads the next packet with audio into `packet`, which is empty.
    fn next(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        loop {
            if !self.packet(packet)? {
                return Ok(false);
            }
            if self.headers_left == 0 {
                if packet.is_empty() {
                    continue;
                }
                return Ok(true);
            }
            self.headers_left -= 1;
            packet.clear();
        }
    }

    /// The first packets with audio.
    fn first(&mut self) -> Result<Vec<Vec<u8>>, InputError> {
        let mut first = Vec::with_capacity(LOOKED_AT);
        let mut packet = Vec::new();
        while first.len() < LOOKED_AT && self.next(&mut packet)? {
            first.push(std::mem::take(&mut packet));
        }
        Ok(first)
    }
}

impl Packets<Cursor<Vec<u8>>> {
    /// Goes back to the start.
    fn restart(&mut self) {
        self.input.set_position(0);
        self.serial = None;
        self.started = false;
        self.looking = false;
        self.segments.clear();
        self.segment = 0;
        self.headers_left = 2;
    }
}

/// How long an Ogg file plays, from the position that the last page of its
/// first stream states, which is in `end`, the end of the file; `None` when
/// the file ends with a page of another stream, whose time says nothing about
/// this one.
// RFC 7845, section 4: the granule position counts samples at 48 kHz,
// including the pre-skip.
fn duration_from_end(serial: Option<u32>, pre_skip: Option<u16>, end: &[u8]) -> Option<Duration> {
    let serial = serial?.to_le_bytes();
    let (last, position) = (0..end.len()).rev().find_map(|at| {
        let header = end.get(at..at + PAGE_HEADER_LEN)?;
        // The version is 0.
        let is_page = header.starts_with(CAPTURE) && header[4] == 0;
        let position = u64::from_le_bytes(header[6..14].try_into().ok()?);
        // The highest number: no packet ends on this page.
        (is_page && position != u64::MAX).then(|| (&header[14..18], position))
    })?;
    if last != serial {
        return None;
    }
    let samples = position.checked_sub(u64::from(pre_skip?))?;
    (samples > 0).then(|| time(samples))
}

/// How long the Opus streams of an Ogg file play one after the other, from
/// the headers of all its pages. A file that is cut off counts as far as it
/// goes.
fn duration(input: &mut (impl Read + Seek)) -> Option<Duration> {
    /// The Opus stream that is counted.
    struct Stream {
        serial: [u8; 4],
        pre_skip: u64,
        /// The position its last page states.
        end: u64,
    }

    let samples = |stream: Option<Stream>| {
        stream.map_or(0, |stream| stream.end.saturating_sub(stream.pre_skip))
    };
    let mut total = 0_u64;
    let mut stream: Option<Stream> = None;
    let mut started = false;
    let mut segments = Vec::new();
    loop {
        let mut header = [0; PAGE_HEADER_LEN];
        if fill(input, &mut header).ok()? < PAGE_HEADER_LEN || !header.starts_with(CAPTURE) {
            break;
        }
        segments.resize(usize::from(header[PAGE_HEADER_LEN - 1]), 0);
        if fill(input, &mut segments).ok()? < segments.len() {
            break;
        }
        let length: usize = segments.iter().map(|value| usize::from(*value)).sum();
        // As in `Packets::next_page`.
        let first = header[5] & FIRST_PAGE != 0;
        if first && started {
            total = total.saturating_add(samples(stream.take()));
        }
        started = !first;
        let serial = [header[14], header[15], header[16], header[17]];
        if stream.is_none() {
            let mut body = vec![0; length];
            if fill(input, &mut body).ok()? < length {
                break;
            }
            // RFC 7845, section 5.1.
            if body.starts_with(b"OpusHead")
                && let Some(skip) = body.get(10..12)
            {
                stream = Some(Stream {
                    serial,
                    pre_skip: u64::from(u16::from_le_bytes([skip[0], skip[1]])),
                    end: 0,
                });
            }
            continue;
        }
        input.seek_relative(i64::try_from(length).ok()?).ok()?;
        let position = u64::from_le_bytes(header[6..14].try_into().ok()?);
        if let Some(stream) = &mut stream
            && stream.serial == serial
            && position != u64::MAX
        {
            stream.end = position;
        }
    }
    total = total.saturating_add(samples(stream));
    (total > 0).then(|| time(total))
}

/// An Ogg Opus file in memory, played packet by packet without decoding.
///
/// Reads the pages of the file's first logical stream (RFC 3533), skips
/// the `OpusHead` and `OpusTags` header packets (RFC 7845) and hands out
/// the audio packets. Opus streams that follow it in the same file, as in a
/// recording of a live station or in files put together, are played after
/// it. Page checksums are not verified.
///
/// Discord wants packets of 20 ms, the default of `opusenc` and of
/// `ffmpeg`'s libopus encoder. A file with longer or shorter packets has to
/// be decoded: turned into an [`Input`], it is, when the `mixer` feature is
/// on. As an [`OpusSource`] of its own it ends with an error.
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
    packets: Packets<Cursor<Vec<u8>>>,
    /// Whether its packets are 20 ms long.
    regular: bool,
}

impl fmt::Debug for OggOpus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OggOpus")
            .field("len", &self.packets.input.get_ref().len())
            .field("position", &self.packets.input.position())
            .finish_non_exhaustive()
    }
}

impl OggOpus {
    /// Reads the Ogg Opus file `data`.
    ///
    /// # Errors
    ///
    /// [`InputError`] when `data` does not start with an Ogg page whose
    /// first packet is an `OpusHead` header. Without the `mixer` feature,
    /// also when its packets are not 20 ms long.
    pub fn new(data: impl Into<Vec<u8>>) -> Result<Self, InputError> {
        let data = data.into();
        // What is wrong after the header is told when it is played.
        let first = Packets::open(data.as_slice())?.first();
        let regular = first.map_or(true, |first| is_regular(&first));
        if !regular && !cfg!(feature = "mixer") {
            return Err(irregular());
        }
        Ok(Self {
            packets: Packets::open(Cursor::new(data))?,
            regular,
        })
    }

    /// The input that plays it: decoded, if its packets are not what Discord
    /// wants.
    pub(super) fn into_input(self) -> Input {
        #[cfg(feature = "mixer")]
        if !self.regular {
            let duration = self.duration();
            let data: Arc<[u8]> = self.packets.input.into_inner().into();
            let open = move || -> Result<Box<dyn Read + Send>, InputError> {
                Ok(Box::new(Cursor::new(Arc::clone(&data))))
            };
            let decoded = open()
                .and_then(|input| Audio::open(input, Some(Box::new(open))))
                .and_then(|audio| Decoded::new(audio, duration));
            return match decoded {
                Ok(decoded) => Input::pcm(decoded),
                Err(error) => Input::opus(Failed(error)),
            };
        }
        Input::opus(self)
    }
}

impl OpusSource for OggOpus {
    /// From the positions the pages state.
    fn duration(&self) -> Option<Duration> {
        duration(&mut Cursor::new(self.packets.input.get_ref()))
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        // discord: voice-connections.mdx, "Transport Encryption and
        // Sending Voice": one packet is 20 ms of audio.
        let skip = position.as_millis() / 20;
        self.packets.restart();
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
        if !self.regular {
            return Err(irregular());
        }
        self.packets.next(frame)
    }
}

/// An input that could not be started: tells why when it is played.
#[cfg(feature = "mixer")]
struct Failed(InputError);

#[cfg(feature = "mixer")]
impl OpusSource for Failed {
    fn next_frame(&mut self, _frame: &mut Vec<u8>) -> Result<bool, InputError> {
        Err(self.0.clone())
    }
}

/// Plays the Ogg Opus file at `path`, read while it plays.
pub(super) fn file(path: PathBuf) -> Result<Input, InputError> {
    let mut file = open_file(&path)?;
    let packets = Packets::open(&mut file)?;
    let (serial, pre_skip) = (packets.serial, packets.pre_skip);
    let mut end = Vec::new();
    // Without its length it plays as well.
    let _ = file
        .seek(SeekFrom::End(0))
        .and_then(|length| file.seek(SeekFrom::Start(length.saturating_sub(END_LEN))))
        .and_then(|_| (&mut file).take(END_LEN).read_to_end(&mut end));
    let duration = duration_from_end(serial, pre_skip, &end).or_else(|| {
        file.seek(SeekFrom::Start(0)).ok()?;
        duration(&mut BufReader::new(&mut file))
    });
    let open = move || -> Result<Box<dyn Read + Send>, InputError> {
        Ok(Box::new(BufReader::new(open_file(&path)?)))
    };
    Audio::open(open()?, Some(Box::new(open)))?.into_input(duration)
}

/// Plays Ogg Opus audio from `input` while it arrives.
pub(super) fn reader(input: impl Read + Send + 'static) -> Result<Input, InputError> {
    Audio::open(Box::new(input), None)?.into_input(None)
}

/// Opens the audio file at `path`.
pub(super) fn open_file(path: &Path) -> Result<std::fs::File, InputError> {
    std::fs::File::open(path).map_err(|error| {
        InputError::with_source(format!("cannot read {}: {error}", path.display()), error)
    })
}

/// Opens the audio once more, to go back to its start.
type Again = Box<dyn Fn() -> Result<Box<dyn Read + Send>, InputError> + Send>;

/// Ogg Opus audio that is read on a thread of its own.
struct Audio {
    packets: Packets<Box<dyn Read + Send>>,
    /// Packets read already that come before the others.
    first: VecDeque<Vec<u8>>,
    regular: bool,
    /// `None` for audio that arrives while it plays.
    again: Option<Again>,
}

impl Audio {
    fn open(input: Box<dyn Read + Send>, again: Option<Again>) -> Result<Self, InputError> {
        let mut packets = Packets::open(input)?;
        let first = packets.first()?;
        Ok(Self {
            packets,
            regular: is_regular(&first),
            first: first.into(),
            again,
        })
    }

    fn into_input(self, duration: Option<Duration>) -> Result<Input, InputError> {
        if self.regular {
            let can_seek = self.again.is_some();
            let ahead = Ahead::start(self, can_seek)?;
            return Ok(Input::opus(Read20 { ahead, duration }));
        }
        #[cfg(feature = "mixer")]
        {
            Decoded::new(self, duration).map(Input::pcm)
        }
        #[cfg(not(feature = "mixer"))]
        {
            Err(irregular())
        }
    }

    /// Reads the next packet into `packet`, which is empty.
    fn packet(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        if let Some(first) = self.first.pop_front() {
            *packet = first;
            return Ok(true);
        }
        self.packets.next(packet)
    }

    /// Goes to the packet that plays at `position` and returns how many
    /// samples per channel of it come before; `None` when that is past the
    /// end.
    fn go_to(&mut self, position: Duration) -> Result<Option<usize>, InputError> {
        let Some(again) = &self.again else {
            return Ok(None);
        };
        self.packets = Packets::open(again()?)?;
        self.first.clear();
        let mut left = position.as_nanos() * 48_000 / 1_000_000_000;
        let mut packet = Vec::new();
        while self.packets.next(&mut packet)? {
            // A broken one plays for 20 ms.
            let samples = samples(&packet).unwrap_or(PACKET_SAMPLES) as u128;
            if samples > left {
                self.first.push_back(packet);
                return Ok(Some(usize::try_from(left).unwrap_or(0)));
            }
            left -= samples;
            packet.clear();
        }
        Ok(None)
    }
}

/// The packets as they are.
impl Produce for Audio {
    type Unit = u8;
    const WHOLE: bool = true;

    fn next(&mut self, output: &mut Vec<u8>) -> Result<bool, InputError> {
        self.packet(output)
    }

    fn seek(&mut self, position: Duration) -> Result<bool, InputError> {
        Ok(self.go_to(position)?.is_some())
    }
}

/// Packets of 20 ms, read ahead of what plays.
struct Read20 {
    ahead: Ahead<u8>,
    duration: Option<Duration>,
}

impl OpusSource for Read20 {
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        self.ahead.packet(frame)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.ahead.seek(position)
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }
}

/// Packets of any length, decoded ahead of what plays.
#[cfg(feature = "mixer")]
struct Decoded {
    ahead: Ahead,
    duration: Option<Duration>,
}

#[cfg(feature = "mixer")]
impl Decoded {
    fn new(audio: Audio, duration: Option<Duration>) -> Result<Self, InputError> {
        let can_seek = audio.again.is_some();
        let decoding = Decoding {
            audio,
            decoder: Decoder::new().map_err(|error| InputError::new(error.to_string()))?,
            packet: Vec::new(),
            samples: vec![0.0; MAX_PACKET_LEN],
            skip: 0,
        };
        Ok(Self {
            ahead: Ahead::start(decoding, can_seek)?,
            duration,
        })
    }
}

#[cfg(feature = "mixer")]
impl PcmSource for Decoded {
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        self.ahead.read(samples)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.ahead.seek(position)
    }

    fn underruns(&self) -> u64 {
        self.ahead.underruns()
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }
}

#[cfg(feature = "mixer")]
struct Decoding {
    audio: Audio,
    decoder: Decoder,
    packet: Vec<u8>,
    samples: Vec<f32>,
    /// Samples to drop after a jump into the middle of a packet.
    skip: usize,
}

#[cfg(feature = "mixer")]
impl Produce for Decoding {
    type Unit = f32;

    fn next(&mut self, output: &mut Vec<f32>) -> Result<bool, InputError> {
        self.packet.clear();
        if !self.audio.packet(&mut self.packet)? {
            return Ok(false);
        }
        let count = match self.decoder.decode(&self.packet, &mut self.samples) {
            Ok(count) => count,
            Err(error) => {
                // Silence for a broken packet; the track goes on.
                tracing::debug!(%error, "an undecodable packet in an Ogg Opus file");
                self.samples[..FRAME_LEN].fill(0.0);
                FRAME_LEN
            }
        };
        let from = std::mem::take(&mut self.skip).min(count);
        output.extend_from_slice(&self.samples[from..count]);
        Ok(true)
    }

    fn seek(&mut self, position: Duration) -> Result<bool, InputError> {
        self.decoder.reset();
        let Some(skip) = self.audio.go_to(position)? else {
            return Ok(false);
        };
        self.skip = skip * CHANNELS;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::InputKind;
    use super::super::tests::{ogg, page};
    use super::*;

    /// A file in the folder for temporary files, removed at the end.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(name: &str, data: &[u8]) -> Self {
            let name = format!("rda-voice-{}-{name}", std::process::id());
            let path = std::env::temp_dir().join(name);
            std::fs::write(&path, data).unwrap();
            Self(path)
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn passed_on(input: Input) -> Box<dyn OpusSource> {
        match input.kind {
            InputKind::Opus(source) => source,
            #[cfg(feature = "mixer")]
            InputKind::Pcm(_) => panic!("it is decoded"),
        }
    }

    /// The frames of an Opus input, without the silence while it is read.
    fn frames(input: Input) -> Result<Vec<Vec<u8>>, InputError> {
        rest(&mut *passed_on(input))
    }

    fn rest(source: &mut dyn OpusSource) -> Result<Vec<Vec<u8>>, InputError> {
        let mut frames = Vec::new();
        loop {
            let mut frame = Vec::new();
            if !source.next_frame(&mut frame)? {
                return Ok(frames);
            }
            if frame == crate::rtp::SILENCE_FRAME {
                std::thread::yield_now();
            } else {
                frames.push(frame);
            }
        }
    }

    fn packets(count: u8) -> Vec<Vec<u8>> {
        (0..count).map(|number| vec![0xF8, number, 1]).collect()
    }

    #[test]
    fn the_first_bytes_tell_how_long_a_packet_is() {
        // Tenths of a millisecond.
        let lengths: [(&[u8], usize); 6] = [
            (&[0xF8, 1], 200),
            (&[0x18, 1], 600),
            (&[0xF9, 1], 400),
            (&[0xFB, 3, 1], 600),
            (&[0xE0, 1], 25),
            (&[0x78, 1], 200),
        ];
        for (packet, tenths) in lengths {
            assert_eq!(samples(packet), Some(tenths * 48 / 10));
        }
        let broken: [&[u8]; 4] = [&[], &[0xFB], &[0xFB, 0], &[0xFB, 63]];
        for broken in broken {
            assert_eq!(samples(broken), None, "{broken:?}");
        }
        // The last packet may be short.
        assert!(is_regular(&[vec![0xF8], vec![0xE0]]));
        assert!(!is_regular(&[vec![0xE0], vec![0xF8]]));
        assert!(!is_regular(&[vec![0x18]]));
    }

    #[test]
    fn a_file_is_read_while_it_plays() {
        let file = TempFile::new("plays.opus", &ogg(&packets(100)));
        assert_eq!(
            frames(super::file(file.0.clone()).unwrap()).unwrap(),
            packets(100)
        );

        // It goes back also after the end, and past the end it is over.
        let mut source = passed_on(super::file(file.0.clone()).unwrap());
        assert_eq!(rest(&mut *source).unwrap().len(), 100);
        source.seek(Duration::from_millis(1_990)).unwrap();
        assert_eq!(rest(&mut *source).unwrap(), packets(100)[99..]);
        source.seek(Duration::from_secs(2)).unwrap();
        assert!(rest(&mut *source).unwrap().is_empty());

        // One that is cut off ends the track with the reason.
        let mut cut = ogg(&packets(10));
        cut.extend(&page(1, &[&[0xF8; 40]], false)[..50]);
        let file = TempFile::new("cut.opus", &cut);
        let error = frames(super::file(file.0.clone()).unwrap()).unwrap_err();
        assert!(error.to_string().contains("cut off"), "{error}");
        assert!(super::file("no such file".into()).is_err());
    }

    #[test]
    fn the_last_page_tells_how_long_a_file_plays() {
        let head = b"OpusHead\x01\x02\x38\x01\0\0\0\0\0\0\0";
        let mut data = page(1, &[head], false);
        data.extend(page(1, &[b"OpusTags"], false));
        let mut audio = page(1, &[&[0xF8, 1]], false);
        audio[6..14].copy_from_slice(&(48_000_u64 + 0x138).to_le_bytes());
        data.extend(audio);
        // Another stream says nothing about this one.
        data.extend(page(2, &[&[0xF8, 1]], false));
        let second = Some(Duration::from_secs(1));
        assert_eq!(OggOpus::new(data.clone()).unwrap().duration(), second);
        let file = TempFile::new("length.opus", &data);
        assert_eq!(super::file(file.0.clone()).unwrap().duration(), second);
    }

    /// The Opus stream `serial` with `count` packets numbered from `from`,
    /// which says that it plays for `seconds`.
    fn stream(serial: u32, from: u8, count: u8, seconds: u64) -> Vec<u8> {
        let mut data = page(serial, &[b"OpusHead\x01\x02\0\0\0\0\0\0\0\0\0"], false);
        data[5] = FIRST_PAGE;
        data.extend(page(serial, &[b"OpusTags"], false));
        for number in from..from + count {
            let mut audio = page(serial, &[&[0xF8, number, 1]], false);
            audio[6..14].copy_from_slice(&(seconds * 48_000).to_le_bytes());
            data.extend(audio);
        }
        data
    }

    #[test]
    fn streams_that_follow_each_other_play_one_after_the_other() {
        let mut data = stream(1, 0, 30, 2);
        // Its last packet is cut off by what follows.
        let mut cut = page(1, &[&[0xF8; 255]], true);
        cut[6..14].fill(0xFF);
        data.extend(cut);
        // A stream that is not Opus is left out.
        let mut other = page(7, &[b"\x01vorbis"], false);
        other[5] = FIRST_PAGE;
        data.extend(other);
        data.extend(page(7, &[&[1, 2, 3]], false));
        data.extend(stream(2, 30, 20, 3));
        // The same number again, as in two copies of a file put together.
        data.extend(stream(2, 50, 10, 4));
        let length = Some(Duration::from_secs(9));

        let mut source = OggOpus::new(data.clone()).unwrap();
        assert_eq!(source.duration(), length);
        assert_eq!(rest(&mut source).unwrap(), packets(60));
        source.seek(Duration::from_millis(900)).unwrap();
        assert_eq!(rest(&mut source).unwrap(), packets(60)[45..]);
        source.seek(Duration::ZERO).unwrap();
        assert_eq!(rest(&mut source).unwrap(), packets(60));

        let file = TempFile::new("streams.opus", &data);
        let input = super::file(file.0.clone()).unwrap();
        assert_eq!(input.duration(), length);
        let mut source = passed_on(input);
        source.seek(Duration::from_millis(700)).unwrap();
        assert_eq!(rest(&mut *source).unwrap(), packets(60)[35..]);

        let live = reader(Cursor::new(data)).unwrap();
        assert_eq!(frames(live).unwrap(), packets(60));
    }

    #[test]
    fn a_reader_plays_while_it_arrives_and_cannot_seek() {
        let mut source = passed_on(reader(Cursor::new(ogg(&packets(60)))).unwrap());
        assert_eq!(source.seek(Duration::ZERO), Err(SeekError::Unsupported));
        assert_eq!(rest(&mut *source).unwrap(), packets(60));
    }

    /// 60 ms packets of a tone.
    #[cfg(feature = "mixer")]
    fn long_packets(count: usize) -> Vec<Vec<u8>> {
        use opus2::{Application, Channels};

        let mut encoder =
            opus2::Encoder::new(48_000, Channels::Stereo, Application::Audio).unwrap();
        let tone: Vec<f32> = (0..3 * FRAME_LEN)
            .map(|index| ((index / 2) as f32 * 0.06).sin() * 0.5)
            .collect();
        (0..count)
            .map(|_| encoder.encode_vec_float(&tone, 4_000).unwrap())
            .collect()
    }

    #[cfg(feature = "mixer")]
    #[test]
    fn packets_that_are_not_20_ms_long_are_decoded() {
        let data = ogg(&long_packets(10));
        let error = OggOpus::new(data.clone())
            .unwrap()
            .next_frame(&mut Vec::new())
            .unwrap_err();
        assert!(error.to_string().contains("20 ms"), "{error}");

        let file = TempFile::new("long.opus", &data);
        for input in [
            Input::bytes(data.clone()).unwrap(),
            Input::from(OggOpus::new(data.clone()).unwrap()),
            super::file(file.0.clone()).unwrap(),
            reader(Cursor::new(data.clone())).unwrap(),
        ] {
            let InputKind::Pcm(mut source) = input.kind else {
                panic!("it is passed on");
            };
            let heard = |source: &mut dyn PcmSource| {
                let mut samples = vec![0.0; FRAME_LEN];
                let mut heard = 0;
                loop {
                    let late = source.underruns();
                    let count = source.read(&mut samples).unwrap();
                    if count == 0 {
                        return heard;
                    }
                    let loud = samples[..count].iter().any(|sample| sample.abs() > 0.1);
                    if loud && source.underruns() == late {
                        heard += count;
                    } else {
                        std::thread::yield_now();
                    }
                }
            };
            // 600 ms.
            assert_eq!(heard(&mut *source), 30 * FRAME_LEN);
            if source.seek(Duration::from_millis(500)).is_ok() {
                assert_eq!(heard(&mut *source), 5 * FRAME_LEN);
            }
        }
    }

    #[cfg(not(feature = "mixer"))]
    #[test]
    fn packets_that_are_not_20_ms_long_need_the_mixer() {
        let error = OggOpus::new(ogg(&[vec![0x18, 1]])).unwrap_err();
        assert!(error.to_string().contains("mixer"), "{error}");
    }
}
