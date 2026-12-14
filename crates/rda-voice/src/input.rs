//! Sources of already-encoded Opus audio.
//!
//! A call plays an [`OpusSource`]: anything that hands out 20 ms Opus
//! frames (48 kHz, stereo), one per tick. This crate does not encode or
//! decode audio yet, so a source must deliver Opus packets as Discord
//! expects them; the two sources here cover the common cases:
//!
//! - [`frames`]: frames you already have in memory, from any iterator.
//! - [`OggOpus`]: an Ogg Opus file (`.opus`, as written by `opusenc` or
//!   `ffmpeg -c:a libopus`), read from memory.
//!
//! Implement [`OpusSource`] for anything else, such as a stream of frames
//! from another process.

use std::fmt;

/// A source of 20 ms Opus frames.
///
/// The call's sender asks for one frame every 20 ms, on its own task, so
/// [`next_frame`](Self::next_frame) must return quickly: no blocking I/O,
/// no waiting. Fetch and buffer data elsewhere and hand out frames from
/// memory.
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

impl OpusSource for OggOpus {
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
mod tests {
    use super::*;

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
    fn refuses_files_that_are_not_ogg_opus() {
        assert!(OggOpus::new(b"RIFF....".to_vec()).is_err());
        assert!(OggOpus::new(page(1, &[b"OpusTags"], false)).is_err());
        let mut cut = page(1, &[b"OpusHead"], false);
        cut.extend(&page(1, &[&[1; 40]], false)[..50]);
        let error = collect(OggOpus::new(cut).unwrap()).unwrap_err();
        assert!(error.to_string().contains("cut off"));
    }
}
