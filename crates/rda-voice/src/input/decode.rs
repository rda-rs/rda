//! Compressed audio files (MP3, AAC, FLAC, ...), decoded while they play.

use std::fmt;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error, SeekErrorKind};
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};

use super::ahead::{Ahead, Produce};
use super::pcm::{CHANNELS, SAMPLE_RATE};
use super::resample::Resampler;
use super::{InputError, PcmSource, SeekError};

/// Damaged packets in a row after which a file counts as broken. A few are
/// normal, for example right after seeking in an MP3 file.
const MAX_DAMAGED: u32 = 100;
/// The largest sample value taken from a file. 1.0 is full scale; files may
/// go a little beyond it.
const LOUDEST: f32 = 8.0;
/// The sample rates that are played.
const RATES: std::ops::RangeInclusive<u32> = 8_000..=192_000;

/// A compressed audio file in memory, decoded while it plays; seekable.
///
/// Reads MP3, AAC (`.m4a`, `.mp4` and `.aac`), FLAC, Ogg Vorbis, Ogg FLAC
/// and WAV files, mono or stereo, at sample rates from 8 to 192 kHz, and
/// converts them to the 48 kHz Discord wants.
/// [`Input::bytes`](super::Input::bytes) uses it for the files the other
/// readers do not play.
///
/// Decoding runs on a thread of its own, half a second ahead of what plays,
/// so it never delays the call. The thread waits while the track is paused
/// and ends with the track. If it cannot keep up, on an overloaded machine,
/// the track is silent for a moment and then goes on where it was;
/// [`CallStats::frames_underrun`](crate::CallStats::frames_underrun) counts
/// those frames.
///
/// Files that will be played often are cheaper as Ogg Opus, which Discord
/// takes as it is: see [`OggOpus`](super::OggOpus).
///
/// # Examples
///
/// ```no_run
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::{Decoded, Input};
///
/// let song = Decoded::new(std::fs::read("song.mp3")?)?;
/// println!("{:?} long", song.duration());
/// let input = Input::from(song);
/// # Ok(()) }
/// ```
pub struct Decoded {
    ahead: Ahead,
    duration: Option<Duration>,
}

impl fmt::Debug for Decoded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoded")
            .field("duration", &self.duration())
            .finish_non_exhaustive()
    }
}

impl Decoded {
    /// Reads the start of the audio file `data` and starts decoding it. The
    /// format is recognized by the file's contents.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the format is not known, the file has no audio
    /// or more than two channels, its sample rate is out of range, or the
    /// decoder's thread could not be started.
    pub fn new(data: impl Into<Vec<u8>>) -> Result<Self, InputError> {
        Self::again(Decoder::new(data.into().into())?)
    }

    /// Like [`new`](Self::new) for the file at `path`, read while it plays.
    pub(super) fn file(path: PathBuf) -> Result<Self, InputError> {
        let open = move || -> Result<Box<dyn MediaSource>, InputError> {
            Ok(Box::new(super::ogg::open_file(&path)?))
        };
        Self::again(Decoder::again(Box::new(open))?)
    }

    fn again(decoder: Decoder) -> Result<Self, InputError> {
        let duration = decoder.duration;
        let ahead = Ahead::start(decoder, true)?;
        Ok(Self { ahead, duration })
    }

    /// Starts decoding audio that arrives while it plays.
    pub(super) fn reader(input: impl Read + Send + 'static) -> Result<Self, InputError> {
        Self::live(Box::new(Arriving(Mutex::new(input))))
    }

    /// Like [`reader`](Self::reader), for the audio library's own kind.
    pub(super) fn live(source: Box<dyn MediaSource>) -> Result<Self, InputError> {
        Ok(Self {
            ahead: Ahead::start(Decoder::open(source, None)?, false)?,
            // What the start of a stream says about a length means nothing.
            duration: None,
        })
    }

    /// How long the file plays, when it says so. Some MP3 and AAC files do
    /// not.
    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }
}

impl PcmSource for Decoded {
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        self.ahead.read(samples)
    }

    /// Continues at `position` as soon as the decoder is there, usually
    /// within one or two frames; until then the track is silent. If the
    /// file turns out to be damaged there, the track ends with that error.
    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.ahead.seek(position)
    }

    /// The silent frames since the start, without the moment the decoder
    /// needs at the start and after a jump.
    fn underruns(&self) -> u64 {
        self.ahead.underruns()
    }

    fn duration(&self) -> Option<Duration> {
        self.duration
    }
}

/// Audio that arrives while it plays. The audio library wants to share it
/// between threads; the lock is never taken.
struct Arriving<R>(Mutex<R>);

impl<R: Read> Read for Arriving<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let input = self.0.get_mut().unwrap_or_else(PoisonError::into_inner);
        input.read(buffer)
    }
}

impl<R> Seek for Arriving<R> {
    fn seek(&mut self, _position: SeekFrom) -> std::io::Result<u64> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

impl<R: Read + Send> MediaSource for Arriving<R> {
    fn is_seekable(&self) -> bool {
        false
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Opens a file once more, from its start.
type Again = Box<dyn Fn() -> Result<Box<dyn MediaSource>, InputError> + Send>;

/// Decodes a file packet by packet to 48 kHz stereo.
struct Decoder {
    /// `None` for audio that arrives while it plays.
    again: Option<Again>,
    /// Whether the end was reached. The readers of some formats cannot
    /// seek after that and have to be made again.
    at_end: bool,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    time_base: Option<TimeBase>,
    duration: Option<Duration>,
    /// The sample rate of the last packet, and its resampler if it is not
    /// 48 kHz.
    rate: u32,
    resampler: Option<Resampler>,
    /// After a jump: packets start before the place, and what comes before
    /// it is dropped.
    skip_to: Option<Duration>,
    damaged: u32,
    /// The packet's samples as they are in the file.
    packet: Vec<f32>,
    stereo: Vec<f32>,
}

fn broken(error: &Error) -> InputError {
    InputError::new(format!("the audio file cannot be played: {error}"))
}

fn check(rate: u32, channels: usize) -> Result<(), InputError> {
    if !RATES.contains(&rate) {
        return Err(InputError::new(format!(
            "the audio is sampled at {rate} Hz; 8000 to 192000 Hz are supported"
        )));
    }
    if !(1..=CHANNELS).contains(&channels) {
        return Err(InputError::new(format!(
            "the audio has {channels} channels; only mono and stereo are supported"
        )));
    }
    Ok(())
}

/// Runs `read`, which reads the start of a file on the caller's thread. The
/// readers of the audio library check their sums only in debug builds, where
/// a made-up header makes some of them panic; that is an error like any
/// other here. (The rest of a file is read on the decoder's thread, whose
/// end [`Decoded`] reports.)
fn contained<T>(read: impl FnOnce() -> T) -> Result<T, InputError> {
    // Nothing that was in use is used again after a panic.
    catch_unwind(AssertUnwindSafe(read))
        .map_err(|_| InputError::new("the audio file is damaged: its start cannot be read"))
}

/// Finds out the format of an audio file and reads its start.
pub(super) fn probe(source: Box<dyn MediaSource>) -> Result<Box<dyn FormatReader>, InputError> {
    let probe = || {
        symphonia::default::get_probe().probe(
            &Hint::new(),
            MediaSourceStream::new(source, Default::default()),
            FormatOptions::default(),
            MetadataOptions::default(),
        )
    };
    contained(probe)?.map_err(|_| {
        InputError::new(
            "the audio is in no supported format: use Ogg Opus, MP3, AAC, FLAC, \
                 Ogg Vorbis or WAV",
        )
    })
}

/// How long a track plays, if the file says so.
pub(super) fn length(track: &Track) -> Option<Duration> {
    let parameters = track.codec_params.as_ref()?.audio()?;
    let frames = track.num_frames.zip(parameters.sample_rate);
    match (frames, track.time_base.zip(track.duration)) {
        (Some((frames, rate)), _) if rate > 0 => Some(Duration::from_nanos(
            u64::try_from(u128::from(frames) * 1_000_000_000 / u128::from(rate))
                .unwrap_or(u64::MAX),
        )),
        (_, Some((base, duration))) => base.calc_duration(duration).and_then(since_start),
        _ => None,
    }
}

impl Decoder {
    fn new(data: Arc<[u8]>) -> Result<Self, InputError> {
        let open = move || -> Result<Box<dyn MediaSource>, InputError> {
            Ok(Box::new(Cursor::new(Arc::clone(&data))))
        };
        Self::again(Box::new(open))
    }

    fn again(again: Again) -> Result<Self, InputError> {
        Self::open(again()?, Some(again))
    }

    fn open(source: Box<dyn MediaSource>, again: Option<Again>) -> Result<Self, InputError> {
        let format = probe(source)?;
        let no_audio = || InputError::new("the file has no audio that can be played");
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(no_audio)?;
        let parameters = track
            .codec_params
            .as_ref()
            .and_then(|parameters| parameters.audio())
            .ok_or_else(no_audio)?;
        // Known for most files; the packets are checked as well.
        if let (Some(rate), Some(channels)) = (parameters.sample_rate, &parameters.channels) {
            check(rate, channels.count())?;
        }
        let options = AudioDecoderOptions::default();
        let decoder = contained(|| {
            symphonia::default::get_codecs().make_audio_decoder(parameters, &options)
        })?
        .map_err(|error| broken(&error))?;
        let duration = length(track);
        Ok(Self {
            again,
            at_end: false,
            track: track.id,
            time_base: track.time_base,
            duration,
            decoder,
            format,
            rate: SAMPLE_RATE,
            resampler: None,
            skip_to: None,
            damaged: 0,
            packet: Vec::new(),
            stereo: Vec::new(),
        })
    }

    fn time(&self, timestamp: Timestamp) -> Option<Duration> {
        since_start(self.time_base?.calc_time(timestamp)?)
    }

    /// Ends the audio: always `false`.
    fn end(&mut self, output: &mut Vec<f32>) -> bool {
        if let Some(resampler) = &mut self.resampler {
            resampler.finish(output);
        }
        self.at_end = true;
        false
    }
}

impl Produce for Decoder {
    type Unit = f32;

    /// Appends the samples of the next packet to `output`; `false` at the
    /// end of the file.
    fn next(&mut self, output: &mut Vec<f32>) -> Result<bool, InputError> {
        let packet = match self.format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) | Err(Error::ResetRequired) => return Ok(self.end(output)),
            // A file that is cut off plays as far as it goes.
            Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(self.end(output));
            }
            Err(error) => return Err(broken(&error)),
        };
        if packet.track_id != self.track {
            return Ok(true);
        }
        let start = self.time(packet.pts);
        let (rate, channels) = match self.decoder.decode(&packet) {
            Ok(audio) => {
                audio.copy_to_vec_interleaved(&mut self.packet);
                (audio.spec().rate(), audio.spec().channels().count())
            }
            Err(error @ (Error::DecodeError(_) | Error::IoError(_))) => {
                self.damaged += 1;
                if self.damaged > MAX_DAMAGED {
                    return Err(broken(&error));
                }
                return Ok(true);
            }
            Err(error) => return Err(broken(&error)),
        };
        if self.packet.is_empty() {
            return Ok(true);
        }
        self.damaged = 0;
        check(rate, channels)?;
        // Files with floating-point samples can hold anything. A value that
        // is no number would stay in the resampler and the equalizer.
        for sample in &mut self.packet {
            *sample = if sample.is_finite() {
                sample.clamp(-LOUDEST, LOUDEST)
            } else {
                0.0
            };
        }
        self.stereo.clear();
        if channels == 1 {
            self.stereo
                .extend(self.packet.iter().flat_map(|sample| [*sample; CHANNELS]));
        } else {
            self.stereo.extend_from_slice(&self.packet);
        }
        let mut from = 0;
        if let (Some(place), Some(start)) = (self.skip_to, start) {
            let early = place.saturating_sub(start).as_nanos() * u128::from(rate) / 1_000_000_000;
            let early = usize::try_from(early).unwrap_or(usize::MAX);
            from = early.saturating_mul(CHANNELS);
            if from >= self.stereo.len() {
                return Ok(true);
            }
        }
        self.skip_to = None;
        if rate != self.rate {
            if let Some(resampler) = &mut self.resampler {
                resampler.finish(output);
            }
            self.resampler = (rate != SAMPLE_RATE).then(|| Resampler::new(rate));
            self.rate = rate;
        }
        match &mut self.resampler {
            Some(resampler) => resampler.push(&self.stereo[from..], output),
            None => output.extend_from_slice(&self.stereo[from..]),
        }
        Ok(true)
    }

    /// Goes on at `position`; `false` when that is past the end.
    fn seek(&mut self, position: Duration) -> Result<bool, InputError> {
        if self.duration.is_some_and(|duration| position >= duration) {
            return Ok(false);
        }
        let Some(time) = Time::try_from_nanos_u128(position.as_nanos()) else {
            return Ok(false);
        };
        if self.at_end
            && let Some(again) = self.again.take()
        {
            *self = Self::again(again)?;
        }
        let to = SeekTo::Time {
            time,
            track_id: Some(self.track),
        };
        match self.format.seek(SeekMode::Accurate, to) {
            Ok(_) => {}
            Err(Error::SeekError(SeekErrorKind::OutOfRange)) => return Ok(false),
            Err(Error::IoError(error)) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(false);
            }
            Err(error) => return Err(broken(&error)),
        }
        self.decoder.reset();
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
        self.damaged = 0;
        self.skip_to = Some(position);
        Ok(true)
    }
}

/// Decodes the start of `file` for the fuzz targets: a few seconds, without
/// the thread, and again after a jump.
#[cfg(any(test, fuzzing))]
pub(crate) fn exhaust(file: &[u8]) {
    let Ok(mut decoder) = Decoder::new(file.into()) else {
        return;
    };
    let mut output = Vec::new();
    for position in [None, Some(Duration::from_millis(300))] {
        if let Some(position) = position
            && !matches!(decoder.seek(position), Ok(true))
        {
            return;
        }
        for _ in 0..500 {
            output.clear();
            if !matches!(decoder.next(&mut output), Ok(true)) {
                break;
            }
            assert!(output.iter().all(|sample| sample.is_finite()));
        }
    }
}

/// The time since the start of the file; `None` before it.
fn since_start(time: Time) -> Option<Duration> {
    Some(Duration::from_nanos(u64::try_from(time.as_nanos()).ok()?))
}

#[cfg(test)]
mod tests {
    use super::super::Input;
    use super::super::ahead::BLOCK;
    use super::*;

    const MP3: &[u8] = include_bytes!("testdata/tone.mp3");
    const M4A: &[u8] = include_bytes!("testdata/tone.m4a");
    const AAC: &[u8] = include_bytes!("testdata/tone.aac");
    const FLAC: &[u8] = include_bytes!("testdata/tone.flac");
    const VORBIS: &[u8] = include_bytes!("testdata/tone.ogg");

    /// Every file is one second of a 1 kHz tone at 44.1 kHz.
    const FILES: [(&str, &[u8]); 5] = [
        ("mp3", MP3),
        ("m4a", M4A),
        ("aac", AAC),
        ("flac", FLAC),
        ("ogg vorbis", VORBIS),
    ];

    fn decode(decoder: &mut Decoder) -> Vec<f32> {
        let mut output = Vec::new();
        while decoder.next(&mut output).unwrap() {}
        output
    }

    /// The frequency of the left channel, from its rising zero crossings.
    fn frequency(samples: &[f32]) -> f64 {
        let left: Vec<f32> = samples.iter().step_by(2).copied().collect();
        let crossings: Vec<usize> = (1..left.len())
            .filter(|at| left[at - 1] < 0.0 && left[*at] >= 0.0)
            .collect();
        let (first, last) = (crossings[0], crossings[crossings.len() - 1]);
        (crossings.len() - 1) as f64 * f64::from(SAMPLE_RATE) / (last - first) as f64
    }

    /// Plays to the end like the mixer, but waits for the decoder instead
    /// of playing silence.
    fn play(source: &mut Decoded) -> Vec<f32> {
        let mut all = Vec::new();
        let mut frame = [0.0; BLOCK];
        loop {
            let count = source.read(&mut frame).unwrap();
            if count == 0 {
                return all;
            }
            if count == BLOCK && frame.iter().all(|sample| *sample == 0.0) {
                std::thread::yield_now();
                continue;
            }
            all.extend_from_slice(&frame[..count]);
        }
    }

    #[test]
    fn every_format_plays_at_its_pitch_and_length() {
        for (name, file) in FILES {
            let mut decoder = Decoder::new(file.into()).unwrap();
            let samples = decode(&mut decoder);
            let seconds = samples.len() as f64 / 2.0 / f64::from(SAMPLE_RATE);
            assert!((0.99..1.07).contains(&seconds), "{name}: {seconds} s");
            let middle = &samples[samples.len() / 8 * 2..samples.len() / 8 * 6];
            let pitch = frequency(middle);
            assert!((pitch - 1_000.0).abs() < 2.0, "{name}: {pitch} Hz");
            let peak = middle.iter().fold(0.0, |max: f32, s| max.max(s.abs()));
            assert!((0.3..0.6).contains(&peak), "{name}: {peak}");
        }
    }

    #[test]
    fn the_length_is_known_before_playing() {
        for (name, file) in [("mp3", MP3), ("m4a", M4A), ("flac", FLAC)] {
            let source = Decoded::new(file).unwrap();
            let seconds = source.duration().unwrap().as_secs_f64();
            assert!((0.99..1.07).contains(&seconds), "{name}: {seconds} s");
        }
    }

    #[test]
    fn seeking_continues_at_the_sample() {
        // FLAC is exact, so the rest must be the same samples.
        let whole = decode(&mut Decoder::new(FLAC.into()).unwrap());
        let mut decoder = Decoder::new(FLAC.into()).unwrap();
        for milliseconds in [500_usize, 100, 0] {
            let position = Duration::from_millis(milliseconds as u64);
            assert!(decoder.seek(position).unwrap());
            let rest = decode(&mut decoder);
            let expected = &whole[milliseconds * 96..];
            assert_eq!(rest.len(), expected.len());
            // The resampler starts from silence, so skip its first frames.
            for (at, (got, want)) in rest.iter().zip(expected).enumerate().skip(200) {
                assert!((got - want).abs() < 1e-4, "{milliseconds} ms, sample {at}");
            }
        }
        assert!(!decoder.seek(Duration::from_secs(60)).unwrap());
    }

    #[test]
    fn every_format_seeks() {
        for (name, file) in FILES {
            let mut decoder = Decoder::new(file.into()).unwrap();
            let whole = decode(&mut decoder).len() as f64 / 96_000.0;
            assert!(decoder.seek(Duration::from_millis(600)).unwrap(), "{name}");
            let rest = decode(&mut decoder).len() as f64 / 96_000.0;
            assert!((whole - rest - 0.6).abs() < 0.06, "{name}: {whole} {rest}");
        }
    }

    #[test]
    fn the_thread_plays_ends_and_goes_back() {
        let whole = decode(&mut Decoder::new(FLAC.into()).unwrap());
        let mut source = Decoded::new(FLAC).unwrap();
        assert_eq!(play(&mut source), whole);
        assert_eq!(source.read(&mut [0.0; BLOCK]).unwrap(), 0, "it stays ended");
        // From the end back into the file, twice in a row.
        source.seek(Duration::from_millis(100)).unwrap();
        source.seek(Duration::from_millis(500)).unwrap();
        let rest = play(&mut source);
        assert_eq!(rest.len(), whole.len() - 500 * 96);
        // Past the end.
        source.seek(Duration::from_secs(60)).unwrap();
        assert!(play(&mut source).is_empty());
    }

    #[test]
    fn a_cut_file_plays_as_far_as_it_goes() {
        for (name, file) in [("mp3", MP3), ("aac", AAC), ("flac", FLAC)] {
            let mut decoder = Decoder::new(file[..file.len() / 2].into()).unwrap();
            let seconds = decode(&mut decoder).len() as f64 / 96_000.0;
            assert!((0.3..0.7).contains(&seconds), "{name}: {seconds} s");
        }
    }

    #[test]
    fn damaged_files_fail_without_a_panic() {
        for (_, file) in FILES {
            for step in [3, 17, 101] {
                let mut file = file.to_vec();
                for byte in file.iter_mut().skip(200).step_by(step) {
                    *byte ^= 0x5A;
                }
                let Ok(mut decoder) = Decoder::new(file.into()) else {
                    continue;
                };
                let mut output = Vec::new();
                while let Ok(true) = decoder.next(&mut output) {
                    output.clear();
                }
            }
        }
    }

    #[test]
    fn floating_point_samples_are_made_playable() {
        let mut file = b"RIFF\x24\x01\0\0WAVEfmt \x10\0\0\0\x03\0\x02\0\x80\xBB\0\0\0\xDC\x05\0\x08\0\x20\0data\0\x01\0\0".to_vec();
        let values = [0.5, f32::NAN, f32::NEG_INFINITY, f32::MAX];
        for sample in values.repeat(16) {
            file.extend(sample.to_le_bytes());
        }
        let samples = decode(&mut Decoder::new(file.into()).unwrap());
        assert_eq!(samples.len(), 64);
        assert_eq!(samples[..4], [0.5, 0.0, 0.0, LOUDEST]);
    }

    #[test]
    fn a_header_that_overflows_is_an_error() {
        // 65535 channels of 32 bits.
        let mut file = b"RIFF\x24\x01\0\0WAVEfmt \x10\0\0\0\x01\0\xFF\xFF\x80\xBB\0\0\0\xDC\x05\0\x08\0\x20\0data\0\x01\0\0".to_vec();
        file.resize(300, 0);
        assert!(Decoder::new(file.clone().into()).is_err());
        assert!(crate::input::Metadata::read(file).is_err());
    }

    #[test]
    fn hostile_files_neither_panic_nor_take_much_memory() {
        let mut random = fastrand::Rng::with_seed(7);
        for (name, file) in FILES {
            for round in 0..ROUNDS {
                let mut file = file.to_vec();
                // Mostly the headers, which tell the readers sizes and
                // counts.
                let area = if round % 4 == 0 { file.len() } else { 256 };
                for _ in 0..random.usize(1..6) {
                    let at = random.usize(..area.min(file.len()));
                    let any = random.u8(..);
                    file[at] = random.choice([0, 1, 0x7F, 0xFF, any]).unwrap();
                }
                let used = allocation_counter::measure(|| {
                    let Ok(mut decoder) = Decoder::new(file.into()) else {
                        return;
                    };
                    let mut output = Vec::new();
                    // A few seconds: longer than any of the files.
                    for _ in 0..500 {
                        output.clear();
                        if !matches!(decoder.next(&mut output), Ok(true)) {
                            break;
                        }
                    }
                    let _ = decoder.seek(Duration::from_millis(300));
                });
                assert!(
                    used.bytes_max < 32 * 1024 * 1024,
                    "{name}, round {round}: {} bytes",
                    used.bytes_max
                );
            }
        }
    }

    /// Changed files per format.
    const ROUNDS: u32 = 40;

    #[test]
    fn input_bytes_recognizes_the_files() {
        for (name, file) in FILES {
            assert!(!Input::bytes(file).unwrap().is_opus(), "{name}");
        }
        let error = Input::bytes(b"<html>not found</html>".to_vec()).unwrap_err();
        assert!(error.to_string().contains("no supported format"), "{error}");
    }

    /// Everything `source` plays.
    fn all(mut source: Decoded) -> usize {
        let mut samples = [0.0; BLOCK];
        let mut heard = 0;
        loop {
            match source.read(&mut samples).unwrap() {
                0 => return heard,
                _ if samples.iter().all(|sample| *sample == 0.0) => std::thread::yield_now(),
                count => heard += count,
            }
        }
    }

    #[test]
    fn files_on_disk_and_readers_play_like_files_in_memory() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/input/testdata/tone.mp3");
        let whole = all(Decoded::new(MP3).unwrap());
        assert!(whole > 0);
        let on_disk = Decoded::file(path.into()).unwrap();
        assert_eq!(on_disk.duration(), Decoded::new(MP3).unwrap().duration());
        assert_eq!(all(on_disk), whole);
        assert_eq!(all(Decoded::reader(MP3).unwrap()), whole);

        let mut arriving = Input::reader(MP3).unwrap();
        assert_eq!(arriving.duration(), None);
        let super::super::InputKind::Pcm(source) = &mut arriving.kind else {
            panic!("it is decoded");
        };
        assert_eq!(source.seek(Duration::ZERO), Err(SeekError::Unsupported));
        assert!(Input::file(path).unwrap().duration().is_some());
        assert!(Input::reader(&b"no audio"[..]).is_err());
    }
}
