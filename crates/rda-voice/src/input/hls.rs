//! HTTP Live Streaming (`.m3u8`, RFC 8216): audio in short pieces, named by
//! a playlist that a live station keeps extending.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_http::fetch::Fetcher;
use rda_rt::tokio::RealClock;
use tokio::sync::mpsc;

use super::InputError;
use super::live::{PIECE, RECONNECTS};

/// The largest playlist, and the largest segment, that is read.
pub(super) const PLAYLIST: usize = 1024 * 1024;
const SEGMENT: usize = 16 * 1024 * 1024;
/// How often a live playlist may come without anything new before the
/// station counts as gone.
const STALLED: u32 = 12;
/// How many segments in a row may be missing, or have no audio, before the
/// stream ends.
const MISSING: u32 = 8;
/// How long a playlist or a segment may take to arrive. A segment lasts a
/// few seconds, so a station that needs longer cannot be listened to.
const LOAD: Duration = Duration::from_secs(30);
/// How often a segment of a finished stream is asked for, and the wait
/// before the second time; it doubles after that. A live stream goes on
/// without the segment instead. Tests ask again at once.
const ATTEMPTS: u32 = 3;
const RETRY: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_millis(500)
};
/// How many segments beyond its own length a playlist may end before the
/// place reached, and how often in a row it may end before it at all,
/// until the station counts as having started again. Before that it is an
/// old copy from a cache.
const BEHIND: u64 = 10;
const OLD_COPIES: u32 = 3;

/// Loads what a playlist names.
pub(super) trait Load: Send + 'static {
    /// Returns the data at `url`, at most `limit` bytes, and the link it
    /// came from after redirects.
    fn load(
        &self,
        url: &str,
        limit: usize,
    ) -> impl Future<Output = Result<(String, Vec<u8>), InputError>> + Send;
}

impl Load for Fetcher {
    async fn load(&self, url: &str, limit: usize) -> Result<(String, Vec<u8>), InputError> {
        let failed = |error: rda_http::fetch::FetchError| InputError::from_source(error);
        let load = async {
            let mut stream = self.open(url).await.map_err(failed)?;
            let mut data = Vec::new();
            while let Some(piece) = stream.next().await.map_err(failed)? {
                if data.len() + piece.len() > limit {
                    return Err(InputError::new("a part of the stream is too large"));
                }
                data.extend_from_slice(&piece);
            }
            Ok((stream.url().to_owned(), data))
        };
        tokio::select! {
            loaded = load => loaded,
            () = RealClock::new().sleep(LOAD) => {
                Err(InputError::new("a part of the stream took too long to arrive"))
            }
        }
    }
}

/// Whether `data` is the start of a playlist.
pub(super) fn is_playlist(data: &[u8]) -> bool {
    let data = data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(data);
    data.starts_with(b"#EXTM3U")
}

/// The link `reference` means in a playlist at `base`. Dots in the path are
/// left to the client.
fn resolve(base: &str, reference: &str) -> String {
    let scheme = reference.find("://");
    if scheme.is_some_and(|end| !reference[..end].contains(['/', '?', '#'])) {
        return reference.to_owned();
    }
    let base = base.split(['?', '#']).next().unwrap_or_default();
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if reference.starts_with("//") {
        return format!("{scheme}:{reference}");
    }
    if reference.starts_with('/') {
        return format!("{scheme}://{host}{reference}");
    }
    if reference.starts_with('?') {
        return format!("{scheme}://{host}{path}{reference}");
    }
    let folder = path.rfind('/').map_or("", |end| &path[..end]);
    format!("{scheme}://{host}{folder}/{reference}")
}

/// The value of `name` in an attribute list (RFC 8216, section 4.2).
fn attribute<'a>(list: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = list;
    while let Some((key, after)) = rest.split_once('=') {
        let (value, next) = match after.strip_prefix('"') {
            Some(quoted) => {
                let (value, next) = quoted.split_once('"')?;
                (value, next.strip_prefix(',').unwrap_or(next))
            }
            None => after.split_once(',').unwrap_or((after, "")),
        };
        if key.trim() == name {
            return Some(value);
        }
        rest = next;
    }
    None
}

/// One piece of audio.
#[derive(Clone, Debug, PartialEq)]
struct Segment {
    /// Its number in the whole stream.
    number: u64,
    seconds: f64,
    /// The link as the playlist has it. It is resolved when it is loaded: a
    /// playlist can name very many segments, and each would hold a copy of
    /// the playlist's own link.
    url: Box<str>,
    /// The start of the MP4 file it belongs to, if it is one; the link is
    /// kept like `url`, once for all the segments that share it.
    header: Option<Arc<str>>,
}

/// A playlist of segments.
#[derive(Debug)]
struct Media {
    /// Where it was found: its links are relative to this one.
    base: String,
    /// The longest a segment may be, and so how often to look for new ones.
    target: Duration,
    segments: Vec<Segment>,
    /// Nothing will be added.
    complete: bool,
}

enum Playlist {
    Media(Media),
    /// Names other playlists; this one has the audio.
    Master(String),
}

/// Reads the playlist `text` found at `base`.
fn parse(base: &str, text: &str) -> Result<Playlist, InputError> {
    let unsupported =
        |what: &str| InputError::new(format!("the stream {what}, which is not supported"));
    let mut media = Media {
        base: base.to_owned(),
        target: Duration::from_secs(10),
        segments: Vec::new(),
        complete: false,
    };
    let mut number: u64 = 0;
    let mut seconds = None;
    let mut header = None;
    let mut variant = None;
    let mut variants = Vec::new();
    let mut renditions = Vec::new();
    for line in text.lines().map(str::trim) {
        let (tag, value) = line.split_once(':').unwrap_or((line, ""));
        match tag {
            "" => {}
            "#EXT-X-STREAM-INF" => variant = Some(value),
            "#EXT-X-MEDIA" if attribute(value, "TYPE") == Some("AUDIO") => renditions.push(value),
            "#EXT-X-TARGETDURATION" => {
                let seconds = value.parse().unwrap_or(10).clamp(1, 60);
                media.target = Duration::from_secs(seconds);
            }
            "#EXT-X-MEDIA-SEQUENCE" => number = value.parse().unwrap_or(0),
            "#EXT-X-ENDLIST" => media.complete = true,
            "#EXTINF" => {
                let length = value.split(',').next().and_then(|n| n.parse().ok());
                seconds = Some(length.filter(|n: &f64| n.is_finite()).unwrap_or(0.0));
            }
            "#EXT-X-KEY" if attribute(value, "METHOD") != Some("NONE") => {
                return Err(unsupported("is encrypted"));
            }
            "#EXT-X-BYTERANGE" => {
                return Err(unsupported("cuts its pieces from one file"));
            }
            "#EXT-X-MAP" => {
                if attribute(value, "BYTERANGE").is_some() {
                    return Err(unsupported("cuts its pieces from one file"));
                }
                header = attribute(value, "URI").map(Arc::from);
            }
            _ if line.starts_with('#') => {}
            _ => {
                if let Some(attributes) = variant.take() {
                    variants.push((attributes, line));
                } else if let Some(seconds) = seconds.take() {
                    media.segments.push(Segment {
                        number,
                        seconds,
                        url: line.into(),
                        header: header.clone(),
                    });
                    number = number.saturating_add(1);
                }
            }
        }
    }
    if variants.is_empty() {
        return Ok(Playlist::Media(media));
    }
    let (attributes, url) = choose(&variants);
    // The audio of a video can have a playlist of its own.
    let own = attribute(attributes, "AUDIO").and_then(|group| {
        let mut group = renditions
            .iter()
            .filter(|rendition| attribute(rendition, "GROUP-ID") == Some(group))
            .filter(|rendition| attribute(rendition, "URI").is_some());
        let usual = |rendition: &&&str| attribute(rendition, "DEFAULT") == Some("YES");
        let first = group.clone().next();
        let chosen = group.find(usual).or(first)?;
        attribute(chosen, "URI")
    });
    Ok(Playlist::Master(resolve(base, own.unwrap_or(url))))
}

/// Of the qualities offered, the best one without a picture, else the
/// smallest.
fn choose<'a>(variants: &[(&'a str, &'a str)]) -> (&'a str, &'a str) {
    let bandwidth = |(attributes, _): &&(&str, &str)| {
        let value = attribute(attributes, "BANDWIDTH");
        value
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let sound_only = |(attributes, _): &&(&str, &str)| {
        attribute(attributes, "RESOLUTION").is_none()
            && attribute(attributes, "CODECS").is_some_and(|codecs| {
                codecs
                    .split(',')
                    .all(|codec| codec.trim().starts_with("mp4a"))
            })
    };
    let best = variants.iter().filter(sound_only).max_by_key(bandwidth);
    *best
        .or_else(|| variants.iter().min_by_key(bandwidth))
        .unwrap_or(&variants[0])
}

fn text(data: &[u8]) -> Result<&str, InputError> {
    std::str::from_utf8(data)
        .ok()
        .filter(|text| is_playlist(text.as_bytes()))
        .map(|text| text.trim_start_matches('\u{FEFF}'))
        .ok_or_else(|| InputError::new("the stream's playlist cannot be read"))
}

/// A stream whose playlist has been read.
pub(super) struct Stream<L> {
    source: L,
    /// The playlist with the segments.
    url: String,
    media: Media,
}

impl<L: Load> Stream<L> {
    /// Reads the playlist `data` found at `url`, and the one it leads to.
    pub(super) async fn open(source: L, url: String, data: &[u8]) -> Result<Self, InputError> {
        let (url, media) = match parse(&url, text(data)?)? {
            Playlist::Media(media) => (url, media),
            Playlist::Master(chosen) => {
                let (url, data) = source.load(&chosen, PLAYLIST).await?;
                match parse(&url, text(&data)?)? {
                    Playlist::Media(media) => (url, media),
                    Playlist::Master(_) => {
                        return Err(InputError::new("the stream's playlists lead in a circle"));
                    }
                }
            }
        };
        if media.segments.is_empty() && media.complete {
            return Err(InputError::new("the stream's playlist is empty"));
        }
        Ok(Self { source, url, media })
    }

    /// Hands on the audio until the stream ends or nobody listens.
    pub(super) async fn receive(self, pieces: mpsc::Sender<io::Result<Vec<u8>>>) {
        let closed = pieces.clone();
        let result = tokio::select! {
            result = self.run(&pieces) => result,
            () = closed.closed() => return,
        };
        if let Err(error) = result {
            let _ = pieces.send(Err(io::Error::other(error.to_string()))).await;
        }
    }

    async fn run(mut self, pieces: &mpsc::Sender<io::Result<Vec<u8>>>) -> Result<(), InputError> {
        let clock = RealClock::new();
        let mut unpacker = Unpacker::default();
        let mut next = self.media.start();
        let mut header: Option<String> = None;
        // Playlists that did not load, and segments that did not load or had
        // no audio, in a row.
        let mut failures = 0;
        let mut missing = 0;
        let mut stalled = 0;
        let mut old_copies = 0;
        loop {
            let mut news = false;
            for segment in std::mem::take(&mut self.media.segments) {
                if segment.number < next {
                    continue;
                }
                next = segment.number.saturating_add(1);
                let start = segment.header.as_deref();
                let start = start.map(|start| resolve(&self.media.base, start));
                let url = resolve(&self.media.base, &segment.url);
                // Its header, unless the last one had the same, and itself.
                let load = || async {
                    let header = match &start {
                        Some(url) if start != header => self.source.load(url, SEGMENT).await?.1,
                        _ => Vec::new(),
                    };
                    let (_, audio) = self.source.load(&url, SEGMENT).await?;
                    Ok::<_, InputError>((header, audio))
                };
                let mut loaded = load().await;
                for attempt in 1..ATTEMPTS {
                    match &loaded {
                        Err(error) if self.media.complete => {
                            tracing::debug!(%error, "a piece of an audio stream is asked for again");
                        }
                        _ => break,
                    }
                    clock.sleep(RETRY * (1 << (attempt - 1))).await;
                    loaded = load().await;
                }
                let (mut data, audio) = match loaded {
                    Ok(loaded) => loaded,
                    Err(error) if self.media.complete || missing == MISSING => {
                        return Err(error);
                    }
                    Err(error) => {
                        // A live station goes on; so does the next piece.
                        tracing::debug!(%error, "a piece of an audio stream is missing");
                        missing += 1;
                        continue;
                    }
                };
                let before = data.len();
                unpacker.unpack(&audio, &mut data)?;
                if data.len() == before {
                    // Nothing slows the stream down while nothing plays, so
                    // it must not go on like this.
                    if missing == MISSING {
                        return Err(InputError::new("the pieces of the stream have no audio"));
                    }
                    missing += 1;
                    continue;
                }
                news = true;
                missing = 0;
                header = start;
                for piece in data.chunks(PIECE) {
                    if pieces.send(Ok(piece.to_vec())).await.is_err() {
                        return Ok(());
                    }
                }
            }
            if self.media.complete {
                return Ok(());
            }
            stalled = if news { 0 } else { stalled + 1 };
            if stalled == STALLED {
                return Err(InputError::new("the station sends nothing new"));
            }
            // RFC 8216, section 6.3.4: half the time when nothing changed.
            let wait = self.media.target / if news { 1 } else { 2 };
            clock.sleep(wait).await;
            match self.reload().await {
                Ok(media) => {
                    failures = 0;
                    self.media = media;
                    let last = self.media.segments.last();
                    let end = last.map_or(next, |last| last.number.saturating_add(1));
                    old_copies = if end < next { old_copies + 1 } else { 0 };
                    let far = self.media.segments.len() as u64 + BEHIND;
                    if old_copies == OLD_COPIES || next.saturating_sub(end) > far {
                        // The station counts from the beginning again.
                        next = self.media.start();
                        old_copies = 0;
                    }
                }
                Err(error) if failures == RECONNECTS => return Err(error),
                Err(error) => {
                    tracing::debug!(%error, "the playlist of an audio stream is missing");
                    failures += 1;
                }
            }
        }
    }

    async fn reload(&self) -> Result<Media, InputError> {
        let (url, data) = self.source.load(&self.url, PLAYLIST).await?;
        match parse(&url, text(&data)?)? {
            Playlist::Media(media) => Ok(media),
            Playlist::Master(_) => Err(InputError::new("the stream's playlist has changed")),
        }
    }
}

impl Media {
    /// The number of the segment to start with.
    fn start(&self) -> u64 {
        let first = self.segments.first().map_or(0, |segment| segment.number);
        if self.complete {
            return first;
        }
        // RFC 8216, section 6.3.3: not closer to the live end than three
        // times the target duration.
        let mut left = self.target.as_secs_f64() * 3.0;
        for segment in self.segments.iter().rev() {
            left -= segment.seconds;
            if left <= 0.0 {
                return segment.number;
            }
        }
        first
    }
}

/// Takes the audio out of segments: as it is, or from an MPEG transport
/// stream.
#[derive(Default)]
struct Unpacker {
    /// The packet ID of the table that describes the program.
    table: Option<u16>,
    /// The packet ID of the audio.
    audio: Option<u16>,
}

/// The size of a transport stream packet, and its first byte (ISO/IEC
/// 13818-1, section 2.4.3).
const PACKET: usize = 188;
const SYNC: u8 = 0x47;

impl Unpacker {
    /// Appends the audio of `segment` to `output`.
    fn unpack(&mut self, segment: &[u8], output: &mut Vec<u8>) -> Result<(), InputError> {
        if segment.first() == Some(&SYNC) && segment.get(PACKET).is_none_or(|next| *next == SYNC) {
            for packet in segment.as_chunks::<PACKET>().0 {
                // A damaged packet is left out.
                let _ = self.packet(packet, output);
            }
            if self.audio.is_none() {
                return Err(InputError::new("the stream has no MP3 or AAC audio"));
            }
            return Ok(());
        }
        output.extend_from_slice(without_tag(segment));
        Ok(())
    }

    /// `None` when the packet has nothing to say or is damaged.
    fn packet(&mut self, packet: &[u8; PACKET], output: &mut Vec<u8>) -> Option<()> {
        if packet[0] != SYNC || packet[1] & 0x80 != 0 || packet[3] & 0x10 == 0 {
            return None;
        }
        let id = u16::from_be_bytes([packet[1] & 0x1F, packet[2]]);
        let starts = packet[1] & 0x40 != 0;
        let mut payload = &packet[4..];
        if packet[3] & 0x20 != 0 {
            // The adaptation field: its length, then as many bytes.
            payload = payload.get(1 + usize::from(payload[0])..)?;
        }
        if Some(id) == self.audio {
            if starts {
                // The header of a PES packet: 9 bytes, the last of which
                // says how many follow.
                if !payload.starts_with(&[0, 0, 1]) {
                    return None;
                }
                payload = payload.get(9 + usize::from(*payload.get(8)?)..)?;
            }
            output.extend_from_slice(payload);
        } else if id == 0 && starts {
            // Programs: 2 bytes number, 2 bytes packet ID. Number 0 is not a
            // program.
            let programs = section(payload, 0x00)?.get(8..)?.as_chunks::<4>().0;
            let program = programs.iter().find(|entry| entry[..2] != [0, 0])?;
            self.table = Some(u16::from_be_bytes([program[2] & 0x1F, program[3]]));
        } else if Some(id) == self.table && starts {
            let table = section(payload, 0x02)?;
            let length = usize::from(u16::from_be_bytes([table.get(10)? & 0x0F, *table.get(11)?]));
            let mut streams = table.get(12 + length..)?;
            while let [kind, high, low, more, length, rest @ ..] = streams {
                // MPEG-1 and MPEG-2 audio, and AAC with ADTS headers.
                if matches!(kind, 0x03 | 0x04 | 0x0F) {
                    self.audio = Some(u16::from_be_bytes([high & 0x1F, *low]));
                    break;
                }
                let length = usize::from(u16::from_be_bytes([more & 0x0F, *length]));
                streams = rest.get(length..)?;
            }
        }
        Some(())
    }
}

/// The table of this `kind` at the start of a payload, without its checksum.
fn section(payload: &[u8], kind: u8) -> Option<&[u8]> {
    let section = payload.get(1 + usize::from(*payload.first()?)..)?;
    let [found, high, low, ..] = section else {
        return None;
    };
    let length = usize::from(u16::from_be_bytes([high & 0x0F, *low]));
    let end = (3 + length).checked_sub(4)?;
    (*found == kind).then(|| section.get(..end)).flatten()
}

/// Segments of plain AAC or MP3 start with an ID3 tag that has the time, in
/// the middle of the audio (RFC 8216, section 3.4).
fn without_tag(data: &[u8]) -> &[u8] {
    if !data.starts_with(b"ID3") {
        return data;
    }
    let Some(size) = data.get(6..10) else {
        return data;
    };
    let size = size
        .iter()
        .fold(0, |size, byte| size << 7 | usize::from(byte & 0x7F));
    data.get(10 + size..).unwrap_or_default()
}

/// Reads anything as a playlist and as a segment, for the fuzz targets.
#[cfg(any(test, fuzzing))]
pub(crate) fn exhaust(data: &[u8]) {
    if let Ok(text) = std::str::from_utf8(data)
        && let Ok(Playlist::Media(media)) = parse("https://example.com/a/b.m3u8?c", text)
    {
        media.start();
    }
    let mut output = Vec::new();
    let _ = Unpacker::default().unpack(data, &mut output);
    assert!(output.len() <= data.len());
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use super::*;

    const BASE: &str = "https://radio.example.com/live/main.m3u8?key=1";

    /// Answers by the last part of the link; several answers one after the
    /// other, the last one again and again.
    #[derive(Clone, Default)]
    struct Files {
        files: Arc<HashMap<&'static str, Vec<Vec<u8>>>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl Files {
        fn new(files: impl IntoIterator<Item = (&'static str, Vec<Vec<u8>>)>) -> Self {
            Self {
                files: Arc::new(files.into_iter().collect()),
                asked: Arc::default(),
            }
        }

        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Load for Files {
        async fn load(&self, url: &str, _: usize) -> Result<(String, Vec<u8>), InputError> {
            let name = url.rsplit('/').next().unwrap().to_owned();
            let before = {
                let mut asked = self.asked.lock().unwrap();
                asked.push(name.clone());
                asked.iter().filter(|other| **other == name).count() - 1
            };
            let answers = self.files.get(name.as_str());
            let answers = answers.ok_or_else(|| InputError::new(format!("no {name}")))?;
            let answer = answers[before.min(answers.len() - 1)].clone();
            if answer == BUSY {
                return Err(InputError::new("busy"));
            }
            Ok((url.to_owned(), answer))
        }
    }

    /// A file with this content fails to load.
    const BUSY: &[u8] = b"503";

    async fn collect(files: &Files, playlist: &str) -> (Vec<u8>, Option<String>) {
        let stream = Stream::open(files.clone(), BASE.to_owned(), playlist.as_bytes());
        let stream = stream.await.unwrap();
        let (send, mut pieces) = mpsc::channel(4);
        let task = tokio::spawn(stream.receive(send));
        let mut all = Vec::new();
        let mut error = None;
        while let Some(piece) = pieces.recv().await {
            match piece {
                Ok(piece) => all.extend(piece),
                Err(failed) => error = Some(failed.to_string()),
            }
        }
        task.await.unwrap();
        (all, error)
    }

    fn seconds(file: Vec<u8>) -> f64 {
        let source = std::io::Cursor::new(file);
        let source = Box::new(symphonia::core::io::ReadOnlySource::new(source));
        let mut source = super::super::Decoded::live(source).unwrap();
        let mut samples = 0;
        let mut frame = [0.0; 1_920];
        loop {
            let late = super::super::PcmSource::underruns(&source);
            match super::super::PcmSource::read(&mut source, &mut frame).unwrap() {
                0 => return f64::from(samples) / 96_000.0,
                _ if super::super::PcmSource::underruns(&source) > late => {
                    std::thread::yield_now();
                }
                count if samples == 0 && frame[..count].iter().all(|s| *s == 0.0) => {
                    std::thread::yield_now();
                }
                count => samples += i32::try_from(count).unwrap(),
            }
        }
    }

    #[test]
    fn links_are_relative_to_the_playlist() {
        for (reference, expected) in [
            ("a.ts", "https://radio.example.com/live/a.ts"),
            (
                "../a.ts?b=/c",
                "https://radio.example.com/live/../a.ts?b=/c",
            ),
            ("/a.ts", "https://radio.example.com/a.ts"),
            ("//cdn.example.com/a.ts", "https://cdn.example.com/a.ts"),
            ("?part=2", "https://radio.example.com/live/main.m3u8?part=2"),
            ("https://example.org/a.ts", "https://example.org/a.ts"),
            (
                "a.ts?from=https://b",
                "https://radio.example.com/live/a.ts?from=https://b",
            ),
        ] {
            assert_eq!(resolve(BASE, reference), expected);
        }
        assert_eq!(
            resolve("https://example.com", "a.ts"),
            "https://example.com/a.ts"
        );
    }

    #[test]
    fn the_best_quality_without_a_picture_is_chosen() {
        let chosen = |text: &str| match parse(BASE, text).unwrap() {
            Playlist::Master(url) => url.rsplit('/').next().unwrap().to_owned(),
            Playlist::Media(_) => panic!("it names other playlists"),
        };
        let sound = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=64000,CODECS=\"mp4a.40.2\"\nlow.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=192000,CODECS=\"mp4a.40.2\"\nhigh.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.4d401f,mp4a.40.2\"\nvideo.m3u8\n";
        assert_eq!(chosen(sound), "high.m3u8");
        let video = "#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=1x1\nlarge.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=1x1\nsmall.m3u8\n";
        assert_eq!(chosen(video), "small.m3u8");
        let apart = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"x, y\",URI=\"other.m3u8\"\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"sound.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=1x1,AUDIO=\"a\"\nvideo.m3u8\n";
        assert_eq!(chosen(apart), "sound.m3u8");
    }

    #[test]
    fn what_cannot_be_played_is_an_error() {
        for (line, reason) in [
            ("#EXT-X-KEY:METHOD=AES-128,URI=\"k\"", "encrypted"),
            ("#EXT-X-BYTERANGE:100@0", "one file"),
            ("#EXT-X-MAP:URI=\"a\",BYTERANGE=\"9@0\"", "one file"),
        ] {
            let text = format!("#EXTM3U\n{line}\n#EXTINF:1,\na.ts\n");
            let error = parse(BASE, &text).err().unwrap().to_string();
            assert!(error.contains(reason), "{error}");
        }
        assert!(parse(BASE, "#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n").is_ok());
    }

    #[test]
    fn a_live_stream_starts_three_lengths_before_its_end() {
        let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:70\n".to_owned();
        for number in 0..10 {
            text += &format!("#EXTINF:4.0,\n{number}.ts\n");
        }
        let start = |text: &str| match parse(BASE, text).unwrap() {
            Playlist::Media(media) => media.start(),
            Playlist::Master(_) => panic!("it has segments"),
        };
        assert_eq!(start(&text), 77);
        text += "#EXT-X-ENDLIST\n";
        assert_eq!(start(&text), 70);
    }

    #[tokio::test]
    async fn transport_streams_and_mp4_pieces_play() {
        let files = Files::new([
            (
                "ts.m3u8",
                vec![
                    b"#EXTM3U\n#EXTINF:0.5,\nt0.ts\n#EXTINF:0.5,\nt1.ts\n#EXTINF:0.1,\nt2.ts\n#EXT-X-ENDLIST"
                        .to_vec(),
                ],
            ),
            ("t0.ts", vec![include_bytes!("testdata/hls/t0.ts").to_vec()]),
            ("t1.ts", vec![include_bytes!("testdata/hls/t1.ts").to_vec()]),
            ("t2.ts", vec![include_bytes!("testdata/hls/t2.ts").to_vec()]),
            ("init.mp4", vec![include_bytes!("testdata/hls/init.mp4").to_vec()]),
            ("f0.m4s", vec![include_bytes!("testdata/hls/f0.m4s").to_vec()]),
            ("f1.m4s", vec![include_bytes!("testdata/hls/f1.m4s").to_vec()]),
            ("f2.m4s", vec![include_bytes!("testdata/hls/f2.m4s").to_vec()]),
        ]);
        let master = "#EXTM3U\r\n#EXT-X-STREAM-INF:BANDWIDTH=1\r\nts.m3u8\r\n";
        let mp4 = "#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:0.5,\nf0.m4s\n#EXTINF:0.5,\nf1.m4s\n#EXTINF:0.1,\nf2.m4s\n#EXT-X-ENDLIST";
        for playlist in [master, mp4] {
            let (audio, error) = collect(&files, playlist).await;
            assert_eq!(error, None);
            let length = tokio::task::spawn_blocking(|| seconds(audio))
                .await
                .unwrap();
            assert!((0.98..1.1).contains(&length), "{length} s");
        }
        let headers = files
            .asked()
            .iter()
            .filter(|name| *name == "init.mp4")
            .count();
        assert_eq!(headers, 1, "the header is needed once");
    }

    #[tokio::test]
    async fn a_live_playlist_is_read_again_and_nothing_plays_twice() {
        let list = |first: u32, last: u32, end: &str| {
            let mut text =
                format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
            for number in first..=last {
                text += &format!("#EXTINF:1,\n{number}.aac\n");
            }
            (text + end).into_bytes()
        };
        // Plain audio: each piece starts with a tag.
        let piece = |byte: u8| vec![[b"ID3\x04\0\0\0\0\0\x02..".as_slice(), &[byte; 3]].concat()];
        let files = Files::new([
            (
                "main.m3u8?key=1",
                vec![list(2, 4, ""), list(3, 6, "#EXT-X-ENDLIST")],
            ),
            ("1.aac", piece(1)),
            ("2.aac", piece(2)),
            ("3.aac", piece(3)),
            // 4 is missing: a live stream goes on without it.
            ("5.aac", piece(5)),
            ("6.aac", piece(6)),
        ]);
        let first = String::from_utf8(list(1, 3, "")).unwrap();
        let (audio, error) = collect(&files, &first).await;
        assert_eq!(error, None);
        assert_eq!(audio, [1, 1, 1, 2, 2, 2, 3, 3, 3, 5, 5, 5, 6, 6, 6]);
    }

    /// A live playlist of the segments `first` to `last`, each a second.
    fn live(first: u32, last: u32, end: &str) -> Vec<u8> {
        let mut text = format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n");
        for number in first..=last {
            text += &format!("#EXTINF:1,\n{number}.aac\n");
        }
        (text + end).into_bytes()
    }

    #[tokio::test]
    async fn an_old_copy_of_the_playlist_plays_nothing_again() {
        let piece = |byte: u8| vec![vec![byte; 3]];
        let files = Files::new([
            (
                "main.m3u8?key=1",
                vec![live(1, 1, ""), live(3, 4, "#EXT-X-ENDLIST")],
            ),
            ("1.aac", piece(1)),
            ("2.aac", piece(2)),
            ("3.aac", piece(3)),
            ("4.aac", piece(4)),
        ]);
        let first = String::from_utf8(live(1, 3, "")).unwrap();
        let (audio, error) = collect(&files, &first).await;
        assert_eq!(error, None);
        assert_eq!(audio, [1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4]);
    }

    #[tokio::test]
    async fn a_station_whose_pieces_are_all_missing_ends() {
        let lists = (0..6).map(|step| live(1 + 3 * step, 3 + 3 * step, ""));
        let files = Files::new([("main.m3u8?key=1", lists.skip(1).collect())]);
        let first = String::from_utf8(live(1, 3, "")).unwrap();
        let (audio, error) = collect(&files, &first).await;
        assert!(audio.is_empty());
        assert!(error.is_some_and(|error| error.starts_with("no ")));
    }

    #[tokio::test]
    async fn a_missing_piece_of_a_finished_stream_is_an_error() {
        let playlist = "#EXTM3U\n#EXTINF:1,\ngone.ts\n#EXT-X-ENDLIST";
        let files = Files::default();
        let (audio, error) = collect(&files, playlist).await;
        assert!(audio.is_empty());
        assert_eq!(error.as_deref(), Some("no gone.ts"));
        assert_eq!(files.asked(), ["gone.ts"; 3]);
    }

    #[tokio::test]
    async fn a_piece_of_a_finished_stream_is_asked_for_again() {
        let playlist = "#EXTM3U\n#EXTINF:1,\na.aac\n#EXTINF:1,\nb.aac\n#EXT-X-ENDLIST";
        let files = Files::new([
            ("a.aac", vec![vec![1; 3]]),
            ("b.aac", vec![BUSY.to_vec(), BUSY.to_vec(), vec![2; 3]]),
        ]);
        let (audio, error) = collect(&files, playlist).await;
        assert_eq!(error, None);
        assert_eq!(audio, [1, 1, 1, 2, 2, 2]);
        assert_eq!(files.asked(), ["a.aac", "b.aac", "b.aac", "b.aac"]);
    }

    #[test]
    fn a_playlist_takes_no_more_memory_than_its_text() {
        let base = format!("https://radio.example.com/{}/main.m3u8", "a".repeat(2_000));
        let mut text = format!("#EXTM3U\n#EXT-X-MAP:URI=\"{}.mp4\"\n", "h".repeat(500));
        for number in 0..20 {
            text += &format!("#EXTINF:1,\n{number}.m4s\n");
        }
        let Playlist::Media(media) = parse(&base, &text).unwrap() else {
            panic!("it has segments");
        };
        assert_eq!(media.segments.len(), 20);
        // Every piece of text that is kept, once.
        let kept: std::collections::HashSet<_> = media
            .segments
            .iter()
            .flat_map(|segment| [Some(&*segment.url), segment.header.as_deref()])
            .flatten()
            .map(|text| (text.as_ptr(), text.len()))
            .collect();
        let kept: usize = kept.iter().map(|(_, length)| length).sum();
        assert!(kept <= text.len(), "{kept} bytes of {}", text.len());
    }

    #[tokio::test]
    async fn a_stream_whose_pieces_have_no_audio_ends() {
        let empty = b"ID3\x04\0\0\0\0\0\0".to_vec();
        let files = Files::new([
            ("1.aac", vec![vec![1; 3]]),
            ("e.aac", vec![empty]),
            ("init.mp4", vec![vec![9; 4]]),
        ]);
        let mut playlist = "#EXTM3U\n#EXTINF:1,\n1.aac\n#EXT-X-MAP:URI=\"init.mp4\"\n".to_owned();
        for _ in 0..30 {
            playlist += "#EXTINF:1,\ne.aac\n";
        }
        for end in ["#EXT-X-ENDLIST", ""] {
            files.asked.lock().unwrap().clear();
            let (audio, error) = collect(&files, &format!("{playlist}{end}")).await;
            let start = if end.is_empty() {
                Vec::new()
            } else {
                vec![1; 3]
            };
            assert_eq!(audio, start);
            let error = error.expect("the stream ends with an error");
            assert!(error.contains("no audio"), "{error}");
            let asked = files.asked();
            let pieces = asked.iter().filter(|name| *name == "e.aac").count();
            assert_eq!(pieces, MISSING as usize + 1);
        }
    }

    #[tokio::test]
    async fn a_few_pieces_without_audio_are_left_out() {
        let empty = b"ID3\x04\0\0\0\0\0\0".to_vec();
        let files = Files::new([("1.aac", vec![vec![1; 3]]), ("e.aac", vec![empty])]);
        let playlist =
            "#EXTM3U\n#EXTINF:1,\n1.aac\n#EXTINF:1,\ne.aac\n#EXTINF:1,\n1.aac\n#EXT-X-ENDLIST";
        let (audio, error) = collect(&files, playlist).await;
        assert_eq!(error, None);
        assert_eq!(audio, [1; 6]);
    }
}
