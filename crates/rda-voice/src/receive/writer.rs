//! Saving received audio to files: Ogg Opus and WAV, one file per user.
//!
//! A [`Recording`](super::Recording) hands out [`VoiceFrame`]s of many
//! users, interleaved. The writers here turn one user's frames into a
//! file:
//!
//! - [`OggOpusWriter`] stores the received Opus frames as they are, in an
//!   Ogg Opus file (RFC 7845): small (about 8 KiB per second of speech),
//!   lossless with respect to what Discord sent, and playable by most
//!   players and browsers.
//! - [`WavWriter`] stores the decoded audio as 16-bit stereo PCM at
//!   48 kHz: large (about 188 KiB per second) but readable by every audio
//!   tool. A WAV file holds at most 4 GiB, a little over six hours.
//!
//! [`PerUser`] keeps one writer per user and routes each frame to its
//! user's writer, creating writers as new users speak.
//!
//! # Timing
//!
//! Discord sends nothing while a member is silent, but the RTP timestamp
//! of a stream keeps counting. The writers fill such pauses with silence,
//! so a file plays in real time from the user's first frame. A file
//! starts with its user's first received frame, not with the recording;
//! the files of different users are therefore not aligned with each
//! other. Pauses longer than [`MAX_FILLED_GAP`] and a change of SSRC (the
//! user left and joined again) are not filled: the audio continues right
//! after the previous frame. The timestamps come from the member's client,
//! so a file never gets more than a few seconds longer than the time that
//! has passed since its first frame ([`VoiceFrame::received_at`]): of a
//! pause that claims to be longer, only the part that fits is filled.
//!
//! The writers are synchronous ([`std::io::Write`]); wrap files in a
//! [`BufWriter`](std::io::BufWriter). Writing a frame does a few small
//! writes, so calling them from an async task is fine for buffered files;
//! for slow sinks, move the writing to
//! [`spawn_blocking`](tokio::task::spawn_blocking).
//!
//! # Examples
//!
//! ```no_run
//! # async fn example(mut recording: rda_voice::receive::Recording) -> std::io::Result<()> {
//! use std::fs::File;
//! use std::io::BufWriter;
//!
//! use rda_voice::receive::writer::{OggOpusWriter, PerUser};
//!
//! let mut files = PerUser::new(|user| {
//!     let file = BufWriter::new(File::create(format!("{user}.ogg"))?);
//!     OggOpusWriter::new(file)
//! });
//! while let Some(frame) = recording.next().await {
//!     files.write_frame(&frame)?;
//! }
//! for (user, file) in files.finish()? {
//!     file.into_inner()?.sync_all()?;
//!     println!("saved {user}.ogg");
//! }
//! # Ok(()) }
//! ```

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Seek, SeekFrom, Write};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::id::UserId;

use super::VoiceFrame;
use crate::codec::{CHANNELS, FRAME_SAMPLES, SAMPLE_RATE};

/// The longest pause, in 48 kHz samples (ten minutes), that the writers
/// fill with silence. A longer pause is treated as a break: the audio
/// after it follows the previous frame directly.
pub const MAX_FILLED_GAP: u32 = 10 * 60 * SAMPLE_RATE;

/// How much longer than the time that passed a file may get: for frames
/// that arrive in a burst, and clocks that do not run alike.
const AHEAD: Duration = Duration::from_secs(5);

/// An Opus frame of 20 ms of silence.
// discord: developers/topics/voice-connections.mdx, "Voice Data
// Interpolation" (five frames of silence, `0xF8, 0xFF, 0xFE`)
const SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];

/// Something that writes the frames of one user to a sink.
///
/// Implemented by [`OggOpusWriter`] and [`WavWriter`]; implement it to
/// store frames in another format and still use [`PerUser`].
pub trait FrameWriter {
    /// What [`finish`](Self::finish) gives back, usually the sink.
    type Output;

    /// Writes one frame. Frames of one user must come in the order the
    /// recording hands them out.
    ///
    /// # Errors
    ///
    /// When the sink fails, or the format cannot hold more audio.
    fn write_frame(&mut self, frame: &VoiceFrame) -> io::Result<()>;

    /// Completes the file (trailing pages, sizes in headers) and returns
    /// the sink.
    ///
    /// # Errors
    ///
    /// When the sink fails.
    fn finish(self) -> io::Result<Self::Output>;
}

/// Tracks the RTP timestamps of one user's frames and tells how much
/// silence goes before the next one.
#[derive(Clone, Copy, Debug, Default)]
struct Timeline {
    /// The SSRC and the timestamp right after the last frame.
    next: Option<(u32, u32)>,
    /// When the first frame came.
    start: Option<Mono>,
    /// The samples written since, silence included.
    written: u64,
}

impl Timeline {
    /// Returns the samples of silence to write before `frame`, which
    /// lasts `samples`, and moves past it.
    fn advance(&mut self, frame: &VoiceFrame, samples: u32) -> u32 {
        let gap = match self.next {
            Some((ssrc, expected)) if ssrc == frame.ssrc => {
                let gap = frame.timestamp.wrapping_sub(expected);
                // A "negative" gap (an overlapping or older timestamp) or
                // an overly long one is a break, not silence.
                if gap <= MAX_FILLED_GAP { gap } else { 0 }
            }
            _ => 0,
        };
        self.next = Some((frame.ssrc, frame.timestamp.wrapping_add(samples)));
        let start = *self.start.get_or_insert(frame.received_at);
        let passed = frame.received_at.saturating_duration_since(start) + AHEAD;
        let passed = passed.as_millis() * u128::from(SAMPLE_RATE / 1_000);
        let room = passed.saturating_sub(u128::from(self.written));
        let gap = gap.min(u32::try_from(room).unwrap_or(u32::MAX));
        self.written += u64::from(gap) + u64::from(samples);
        gap
    }
}

/// The duration of a frame's audio in samples per channel.
fn frame_samples(frame: &VoiceFrame) -> u32 {
    let samples = frame.pcm.len() / CHANNELS;
    if samples == 0 {
        FRAME_SAMPLES as u32
    } else {
        u32::try_from(samples).unwrap_or(u32::MAX)
    }
}

/// The CRC-32 of Ogg pages: polynomial `0x04C11DB7`, initial value 0, no
/// reflection, no final XOR (RFC 3533, section 6).
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = (index as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

fn ogg_crc(data: &[u8]) -> u32 {
    data.iter().fold(0, |crc, &byte| {
        (crc << 8) ^ CRC_TABLE[usize::from((crc >> 24) as u8 ^ byte)]
    })
}

/// Ogg page header flags (RFC 3533, section 6).
const BEGINNING_OF_STREAM: u8 = 0x02;
const END_OF_STREAM: u8 = 0x04;
/// The most lacing values (segments) a page holds.
const MAX_SEGMENTS: usize = 255;
/// Pages are flushed once their data reaches this size, so a reader gets
/// audio about every second of speech.
const PAGE_DATA_TARGET: usize = 4096;

/// Writes one user's received Opus frames as an Ogg Opus file.
///
/// The frames are stored as Discord sent them (after decryption), so the
/// file has the original quality without any re-encoding. A frame lost
/// on the way (see [`VoiceFrame::is_concealed`]) and pauses (see the
/// [module docs](self)) are stored as Opus silence frames.
///
/// Call [`finish`](Self::finish) at the end: it writes the last page,
/// marked as the end of the stream. A file whose writer was dropped
/// without it misses its last second or so of audio.
pub struct OggOpusWriter<W: Write> {
    sink: W,
    serial: u32,
    sequence: u32,
    /// Samples written so far: the granule position.
    granule: u64,
    timeline: Timeline,
    /// The lacing values and data of the page being filled.
    segments: Vec<u8>,
    data: Vec<u8>,
    /// The page header and body being written.
    page: Vec<u8>,
}

impl<W: Write> fmt::Debug for OggOpusWriter<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OggOpusWriter")
            .field("serial", &self.serial)
            .field("granule", &self.granule)
            .finish_non_exhaustive()
    }
}

impl<W: Write> OggOpusWriter<W> {
    /// Starts an Ogg Opus file in `sink`: writes its `OpusHead` and
    /// `OpusTags` headers (stereo, 48 kHz).
    ///
    /// # Errors
    ///
    /// When writing the headers fails.
    pub fn new(sink: W) -> io::Result<Self> {
        Self::with_serial(sink, 0x5244_4131)
    }

    /// Like [`new`](Self::new), with the Ogg stream serial number
    /// `serial`. The serial only matters when several streams are put
    /// into one Ogg file, where each needs its own.
    ///
    /// # Errors
    ///
    /// When writing the headers fails.
    pub fn with_serial(sink: W, serial: u32) -> io::Result<Self> {
        let mut writer = Self {
            sink,
            serial,
            sequence: 0,
            granule: 0,
            timeline: Timeline::default(),
            segments: Vec::with_capacity(MAX_SEGMENTS),
            data: Vec::with_capacity(PAGE_DATA_TARGET + 1500),
            page: Vec::with_capacity(27 + MAX_SEGMENTS + PAGE_DATA_TARGET + 1500),
        };
        // The identification header (RFC 7845, section 5.1): version 1,
        // two channels, no pre-skip (the frames are a cut out of a running
        // stream), 48 kHz, no gain, mapping family 0.
        let mut head = Vec::with_capacity(19);
        head.extend_from_slice(b"OpusHead");
        head.push(1);
        head.push(CHANNELS as u8);
        head.extend_from_slice(&0u16.to_le_bytes());
        head.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes());
        head.push(0);
        writer.push_packet(&head);
        writer.write_page(BEGINNING_OF_STREAM)?;
        // The comment header (RFC 7845, section 5.2): a vendor string and
        // no comments.
        let vendor = concat!("rda-voice ", env!("CARGO_PKG_VERSION"));
        let mut tags = Vec::with_capacity(16 + vendor.len());
        tags.extend_from_slice(b"OpusTags");
        tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
        tags.extend_from_slice(vendor.as_bytes());
        tags.extend_from_slice(&0u32.to_le_bytes());
        writer.push_packet(&tags);
        writer.write_page(0)?;
        Ok(writer)
    }

    /// The audio written so far, in 48 kHz samples per channel.
    pub fn samples(&self) -> u64 {
        self.granule
    }

    /// Writes `frame`, after silence for the pause before it.
    ///
    /// # Errors
    ///
    /// When the sink fails.
    pub fn write_frame(&mut self, frame: &VoiceFrame) -> io::Result<()> {
        let samples = frame_samples(frame);
        let gap = self.timeline.advance(frame, samples);
        for _ in 0..gap / FRAME_SAMPLES as u32 {
            self.push_audio(&SILENCE, FRAME_SAMPLES as u32)?;
        }
        match &frame.opus {
            Some(opus) if !opus.is_empty() => self.push_audio(opus, samples),
            _ => self.push_audio(&SILENCE, FRAME_SAMPLES as u32),
        }
    }

    /// Writes the last page, marked as the end of the stream, and returns
    /// the sink (flushed).
    ///
    /// # Errors
    ///
    /// When the sink fails.
    pub fn finish(mut self) -> io::Result<W> {
        self.write_page(END_OF_STREAM)?;
        self.sink.flush()?;
        Ok(self.sink)
    }

    /// Adds an audio packet of `samples` and flushes the page when full.
    fn push_audio(&mut self, packet: &[u8], samples: u32) -> io::Result<()> {
        if self.segments.len() + packet.len() / 255 + 1 > MAX_SEGMENTS {
            self.write_page(0)?;
        }
        self.push_packet(packet);
        self.granule += u64::from(samples);
        if self.data.len() >= PAGE_DATA_TARGET {
            self.write_page(0)?;
        }
        Ok(())
    }

    /// Adds `packet` to the page being filled: lacing values of 255 and a
    /// last one below 255 (0 when the length is a multiple of 255).
    fn push_packet(&mut self, packet: &[u8]) {
        let full = packet.len() / 255;
        self.segments.extend(std::iter::repeat_n(255, full));
        self.segments.push((packet.len() % 255) as u8);
        self.data.extend_from_slice(packet);
    }

    /// Writes the page being filled (RFC 3533, section 6). A page with no
    /// packets is written only to carry the end-of-stream flag.
    fn write_page(&mut self, flags: u8) -> io::Result<()> {
        if self.segments.is_empty() && flags & END_OF_STREAM == 0 {
            return Ok(());
        }
        let page = &mut self.page;
        page.clear();
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(flags);
        page.extend_from_slice(&self.granule.to_le_bytes());
        page.extend_from_slice(&self.serial.to_le_bytes());
        page.extend_from_slice(&self.sequence.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(self.segments.len() as u8);
        page.extend_from_slice(&self.segments);
        page.extend_from_slice(&self.data);
        let crc = ogg_crc(page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        self.sink.write_all(page)?;
        self.sequence = self.sequence.wrapping_add(1);
        self.segments.clear();
        self.data.clear();
        Ok(())
    }
}

impl<W: Write> FrameWriter for OggOpusWriter<W> {
    type Output = W;

    fn write_frame(&mut self, frame: &VoiceFrame) -> io::Result<()> {
        Self::write_frame(self, frame)
    }

    fn finish(self) -> io::Result<W> {
        Self::finish(self)
    }
}

/// The size of a canonical WAV header (RIFF, `fmt ` and `data` chunks).
const WAV_HEADER: u32 = 44;
/// Bytes per sample frame: two channels of 16 bits.
const WAV_BLOCK: u32 = CHANNELS as u32 * 2;

/// Writes one user's decoded audio as a 16-bit stereo 48 kHz WAV file.
///
/// Pauses (see the [module docs](self)) are written as silence; frames
/// lost on the way hold their loss concealment, as decoded. The sizes in
/// the header are set by [`finish`](Self::finish), which needs the sink
/// to be seekable; a file whose writer was dropped without it has sizes
/// of zero, which many tools refuse.
///
/// A WAV file holds at most 4 GiB of audio (about 6 h 12 min); a frame
/// that would go past it fails with [`io::ErrorKind::FileTooLarge`] and
/// is not written.
pub struct WavWriter<W: Write + Seek> {
    sink: W,
    /// Bytes of audio written so far.
    written: u32,
    timeline: Timeline,
    /// The samples of a frame converted to bytes.
    buffer: Vec<u8>,
}

impl<W: Write + Seek> fmt::Debug for WavWriter<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WavWriter")
            .field("written", &self.written)
            .finish_non_exhaustive()
    }
}

impl<W: Write + Seek> WavWriter<W> {
    /// Starts a WAV file in `sink`: writes its header, with sizes to be
    /// set by [`finish`](Self::finish).
    ///
    /// # Errors
    ///
    /// When writing the header fails.
    pub fn new(mut sink: W) -> io::Result<Self> {
        sink.write_all(&wav_header(0))?;
        Ok(Self {
            sink,
            written: 0,
            timeline: Timeline::default(),
            buffer: Vec::with_capacity(FRAME_SAMPLES * WAV_BLOCK as usize),
        })
    }

    /// The audio written so far, in 48 kHz samples per channel.
    pub fn samples(&self) -> u64 {
        u64::from(self.written / WAV_BLOCK)
    }

    /// Writes `frame`, after silence for the pause before it.
    ///
    /// # Errors
    ///
    /// When the sink fails, or with [`io::ErrorKind::FileTooLarge`] when
    /// the frame would take the file past 4 GiB.
    pub fn write_frame(&mut self, frame: &VoiceFrame) -> io::Result<()> {
        let samples = frame_samples(frame);
        let mut timeline = self.timeline;
        let gap = timeline.advance(frame, samples);
        // A frame without audio is written as silence of its duration.
        let pcm =
            &frame.pcm[..(frame.pcm.len() / CHANNELS * CHANNELS).min(samples as usize * CHANNELS)];
        let pcm_samples = (pcm.len() / CHANNELS) as u32;
        let total = (u64::from(gap) + u64::from(samples)) * u64::from(WAV_BLOCK);
        let room = u64::from(u32::MAX - WAV_HEADER - self.written);
        if total > room {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "a WAV file holds at most 4 GiB of audio; start a new file",
            ));
        }
        self.timeline = timeline;
        self.buffer.clear();
        self.buffer.resize(FRAME_SAMPLES * WAV_BLOCK as usize, 0);
        let mut silence =
            (u64::from(gap) + u64::from(samples - pcm_samples)) * u64::from(WAV_BLOCK);
        while silence > 0 {
            let chunk = silence.min(self.buffer.len() as u64) as usize;
            self.sink.write_all(&self.buffer[..chunk])?;
            silence -= chunk as u64;
        }
        self.buffer.clear();
        for &sample in pcm {
            let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            self.buffer.extend_from_slice(&value.to_le_bytes());
        }
        self.sink.write_all(&self.buffer)?;
        // `total` fits: it was checked against the room left.
        self.written += total as u32;
        Ok(())
    }

    /// Sets the sizes in the header and returns the sink (flushed),
    /// positioned at its end.
    ///
    /// # Errors
    ///
    /// When the sink fails.
    pub fn finish(mut self) -> io::Result<W> {
        let end = self.sink.stream_position()?;
        self.sink
            .seek(SeekFrom::Current(-i64::from(WAV_HEADER + self.written)))?;
        self.sink.write_all(&wav_header(self.written))?;
        self.sink.seek(SeekFrom::Start(end))?;
        self.sink.flush()?;
        Ok(self.sink)
    }
}

impl<W: Write + Seek> FrameWriter for WavWriter<W> {
    type Output = W;

    fn write_frame(&mut self, frame: &VoiceFrame) -> io::Result<()> {
        Self::write_frame(self, frame)
    }

    fn finish(self) -> io::Result<W> {
        Self::finish(self)
    }
}

/// A canonical 44-byte WAV header for `data` bytes of 16-bit stereo PCM
/// at 48 kHz.
fn wav_header(data: u32) -> [u8; WAV_HEADER as usize] {
    let mut header = [0u8; WAV_HEADER as usize];
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        header[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    put(b"RIFF");
    put(&(WAV_HEADER - 8 + data).to_le_bytes());
    put(b"WAVE");
    put(b"fmt ");
    put(&16u32.to_le_bytes());
    // Format 1: integer PCM.
    put(&1u16.to_le_bytes());
    put(&(CHANNELS as u16).to_le_bytes());
    put(&SAMPLE_RATE.to_le_bytes());
    put(&(SAMPLE_RATE * WAV_BLOCK).to_le_bytes());
    put(&(WAV_BLOCK as u16).to_le_bytes());
    put(&16u16.to_le_bytes());
    put(b"data");
    put(&data.to_le_bytes());
    header
}

/// One [`FrameWriter`] per user: routes each frame to the writer of its
/// user, and makes a writer with the given function the first time a
/// user's frame comes.
///
/// See the [module docs](self) for an example.
pub struct PerUser<W, F> {
    writers: HashMap<UserId, W>,
    make: F,
}

impl<W, F> fmt::Debug for PerUser<W, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PerUser")
            .field("users", &self.writers.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl<W, F> PerUser<W, F>
where
    W: FrameWriter,
    F: FnMut(UserId) -> io::Result<W>,
{
    /// Creates writers with `make`, which is called with a user's ID the
    /// first time a frame of that user comes; it usually creates a file
    /// named after the user and a writer on it.
    pub fn new(make: F) -> Self {
        Self {
            writers: HashMap::new(),
            make,
        }
    }

    /// Writes `frame` with its user's writer, made first when the user
    /// has none yet.
    ///
    /// # Errors
    ///
    /// When `make` fails (the frame is dropped and `make` is called
    /// again for the user's next frame) or the writer fails.
    pub fn write_frame(&mut self, frame: &VoiceFrame) -> io::Result<()> {
        let writer = match self.writers.entry(frame.user) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert((self.make)(frame.user)?)
            }
        };
        writer.write_frame(frame)
    }

    /// The users that have a writer.
    pub fn users(&self) -> impl Iterator<Item = UserId> + '_ {
        self.writers.keys().copied()
    }

    /// Finishes and removes the writer of `user`, for example when the
    /// user left the call; their next frame starts a new writer.
    ///
    /// Returns `None` when the user has no writer.
    ///
    /// # Errors
    ///
    /// When finishing the writer fails.
    pub fn finish_user(&mut self, user: UserId) -> Option<io::Result<W::Output>> {
        self.writers.remove(&user).map(FrameWriter::finish)
    }

    /// Finishes every writer and returns their outputs by user.
    ///
    /// # Errors
    ///
    /// The first error of a writer that failed to finish; the others are
    /// finished all the same, and their outputs dropped.
    pub fn finish(self) -> io::Result<HashMap<UserId, W::Output>> {
        let mut outputs = HashMap::with_capacity(self.writers.len());
        let mut failure = None;
        for (user, writer) in self.writers {
            match writer.finish() {
                Ok(output) => {
                    outputs.insert(user, output);
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        failure.map_or(Ok(outputs), Err)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;
    use crate::input::{OggOpus, OpusSource};

    fn frame(user: u64, ssrc: u32, timestamp: u32, opus: Option<&[u8]>) -> VoiceFrame {
        VoiceFrame {
            user: UserId::new(user).unwrap(),
            ssrc,
            sequence: 0,
            timestamp,
            received_at: Mono::from_nanos(0),
            pcm: vec![0.5; FRAME_SAMPLES * CHANNELS],
            opus: opus.map(<[u8]>::to_vec),
        }
    }

    fn packets(file: Vec<u8>) -> Vec<Vec<u8>> {
        let mut reader = OggOpus::new(file).unwrap();
        let mut packets = Vec::new();
        let mut packet = Vec::new();
        while reader.next_frame(&mut packet).unwrap() {
            packets.push(std::mem::take(&mut packet));
        }
        packets
    }

    #[test]
    fn computes_the_ogg_crc_of_a_real_page() {
        // The first page of an Ogg Opus file made by opusenc, with its
        // CRC field (bytes 22..26) set to zero.
        let mut page = b"OggS\0\x02\0\0\0\0\0\0\0\0\xa4\x15\0\0\0\0\0\0\0\0\0\0\x01\x13".to_vec();
        page.extend_from_slice(b"OpusHead\x01\x02\x38\x01\x44\xac\0\0\0\0\0");
        assert_eq!(ogg_crc(&page), 0xabaa_da51);
    }

    #[test]
    fn writes_frames_that_read_back_with_silence_in_pauses() {
        let mut writer = OggOpusWriter::new(Vec::new()).unwrap();
        writer
            .write_frame(&frame(1, 7, 1000, Some(b"one")))
            .unwrap();
        // Lost on the way: silence.
        writer.write_frame(&frame(1, 7, 1960, None)).unwrap();
        // Two frames of pause before it.
        writer
            .write_frame(&frame(1, 7, 4840, Some(b"two")))
            .unwrap();
        // A new SSRC: no filling.
        writer
            .write_frame(&frame(1, 9, 5, Some(&[3; 600])))
            .unwrap();
        assert_eq!(writer.samples(), 6 * 960);
        let file = writer.finish().unwrap();
        let silence = SILENCE.to_vec();
        assert_eq!(
            packets(file),
            [
                b"one".to_vec(),
                silence.clone(),
                silence.clone(),
                silence,
                b"two".to_vec(),
                vec![3; 600]
            ]
        );
    }

    #[test]
    fn a_stream_has_the_serial_number_it_was_given() {
        let mut writer = OggOpusWriter::with_serial(Vec::new(), 0x0102_0304).unwrap();
        writer.write_frame(&frame(1, 7, 0, Some(b"one"))).unwrap();
        let file = writer.finish().unwrap();
        // Bytes 14 to 17 of every page (RFC 3533, section 6).
        let starts = file.windows(4).enumerate();
        let pages: Vec<usize> = starts
            .filter(|(_, window)| window == b"OggS")
            .map(|(at, _)| at)
            .collect();
        assert!(pages.len() >= 3, "{pages:?}");
        for at in pages {
            assert_eq!(file[at + 14..at + 18], [4, 3, 2, 1]);
        }
    }

    #[test]
    fn a_pause_is_filled_only_as_far_as_time_has_passed() {
        let mut writer = OggOpusWriter::new(Vec::new()).unwrap();
        let mut timestamp = 0;
        let mut now = Mono::from_nanos(0);
        let mut send = |pause: u32, passed: Duration| {
            timestamp += pause * SAMPLE_RATE;
            now = now.saturating_add(passed);
            let mut frame = frame(1, 7, timestamp, Some(b"a"));
            frame.received_at = now;
            timestamp += FRAME_SAMPLES as u32;
            writer.write_frame(&frame).unwrap();
            writer.samples() / u64::from(SAMPLE_RATE)
        };
        assert_eq!(send(0, Duration::ZERO), 0);
        // The timestamps and the clock agree.
        assert_eq!(send(20, Duration::from_secs(20)), 20);
        // Timestamps that run far ahead of the clock.
        for _ in 0..5 {
            let seconds = send(60, Duration::from_millis(20));
            assert!((20..=26).contains(&seconds), "{seconds} s");
        }
        // Later pauses are filled again once the clock has caught up.
        let seconds = send(30, Duration::from_secs(30));
        assert!((50..=56).contains(&seconds), "{seconds} s");
    }

    #[test]
    fn splits_long_streams_into_pages_with_valid_crcs() {
        let mut writer = OggOpusWriter::new(Vec::new()).unwrap();
        for index in 0..1000u32 {
            let mut opus = vec![index as u8; 255 + index as usize % 3];
            // The first byte of a packet of 20 ms.
            opus[0] = 0xF8;
            writer
                .write_frame(&frame(1, 7, index * 960, Some(&opus)))
                .unwrap();
        }
        let file = writer.finish().unwrap();
        let mut at = 0;
        let mut pages = 0;
        let mut last_flags = 0;
        while at < file.len() {
            let segments = usize::from(file[at + 26]);
            let body: usize = file[at + 27..at + 27 + segments]
                .iter()
                .map(|&lace| usize::from(lace))
                .sum();
            let end = at + 27 + segments + body;
            let mut page = file[at..end].to_vec();
            let crc = u32::from_le_bytes(page[22..26].try_into().unwrap());
            page[22..26].fill(0);
            assert_eq!(ogg_crc(&page), crc, "page {pages}");
            last_flags = file[at + 5];
            pages += 1;
            at = end;
        }
        assert!(pages > 3, "{pages}");
        assert_eq!(last_flags, END_OF_STREAM);
        assert_eq!(packets(file).len(), 1000);
    }

    #[test]
    fn writes_a_wav_file_with_sizes_and_filled_pauses() {
        let mut writer = WavWriter::new(Cursor::new(Vec::new())).unwrap();
        writer.write_frame(&frame(1, 7, 0, Some(b"a"))).unwrap();
        writer.write_frame(&frame(1, 7, 1920, Some(b"b"))).unwrap();
        assert_eq!(writer.samples(), 3 * 960);
        let file = writer.finish().unwrap().into_inner();
        let data = 3 * 960 * 4;
        assert_eq!(file.len(), 44 + data);
        assert_eq!(&file[..4], b"RIFF");
        assert_eq!(
            u32::from_le_bytes(file[4..8].try_into().unwrap()),
            36 + data as u32
        );
        assert_eq!(
            u32::from_le_bytes(file[40..44].try_into().unwrap()),
            data as u32
        );
        let half = (0.5 * f32::from(i16::MAX)) as i16;
        assert_eq!(&file[44..46], half.to_le_bytes());
        // The pause between the frames is silent.
        assert!(file[44 + 960 * 4..44 + 2 * 960 * 4].iter().all(|&b| b == 0));
        assert_eq!(
            &file[44 + 2 * 960 * 4..44 + 2 * 960 * 4 + 2],
            half.to_le_bytes()
        );
    }

    #[test]
    fn routes_frames_to_one_writer_per_user() {
        let mut made = Vec::new();
        let mut files = PerUser::new(|user| {
            made.push(user);
            OggOpusWriter::new(Vec::new())
        });
        files.write_frame(&frame(1, 7, 0, Some(b"a"))).unwrap();
        files.write_frame(&frame(2, 8, 0, Some(b"b"))).unwrap();
        files.write_frame(&frame(1, 7, 960, Some(b"c"))).unwrap();
        let left = files.finish_user(UserId::new(2).unwrap()).unwrap().unwrap();
        assert_eq!(packets(left), [b"b".to_vec()]);
        let outputs = files.finish().unwrap();
        assert_eq!(outputs.len(), 1);
        let file = outputs[&UserId::new(1).unwrap()].clone();
        assert_eq!(packets(file), [b"a".to_vec(), b"c".to_vec()]);
        assert_eq!(made, [UserId::new(1).unwrap(), UserId::new(2).unwrap()]);
    }
}
