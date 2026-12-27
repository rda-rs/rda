//! Playing through an installed FFmpeg.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use rda_base::time::Clock;
use rda_rt::tokio::RealClock;

use super::ahead::{Ahead, BLOCK, Produce};
use super::{Input, InputError, PcmSource, SeekError};

/// Bytes of a sample, a little-endian `f32`.
const SAMPLE: usize = size_of::<f32>();
/// The end of the error output that is kept for the message.
const ERRORS: usize = 2_048;
/// The largest sample taken; 1.0 is full scale.
const LOUDEST: f32 = 8.0;

/// Plays audio through the FFmpeg program: every format, protocol and
/// filter it knows.
///
/// The readers of this crate play the usual files without another program
/// ([`Input::bytes`]). Use FFmpeg for what they do not read (WMA, Opus in
/// WebM, the sound of a video, more than two channels) or for its filters.
/// It must be installed on the machine the bot runs on; the crate does not
/// bring it along.
///
/// A value holds the settings and is cheap to keep and to clone. Each
/// `open_*` method starts one FFmpeg process, which works half a second
/// ahead of what plays, waits while the track is paused, and is ended with
/// the track. Seeking starts it again at the new place.
///
/// # Safety of links and files
///
/// Arguments go to the program one by one, never through a shell, so a name
/// with spaces or quotes is only a name. Still, [`open`](Self::open) lets
/// FFmpeg open whatever the text names, files and addresses in the bot's own
/// network included: never hand it something a user typed. Download users'
/// links with a `Fetcher` (`rda_http::fetch`) and play them with
/// [`open_bytes`](Self::open_bytes), which keeps FFmpeg from opening
/// anything else. The arguments and the program are the application's own
/// choice for the same reason.
///
/// # Examples
///
/// ```no_run
/// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::Ffmpeg;
///
/// // A quarter faster, and every song about equally loud.
/// let ffmpeg = Ffmpeg::new().filter("atempo=1.25").filter("loudnorm");
/// call.play(ffmpeg.open_file("songs/ode.wma").await?);
/// # Ok(()) }
/// ```
///
/// In a [`queue`](crate::queue), a song starts its process while the song
/// before it plays:
///
/// ```no_run
/// # fn example(call: rda_voice::Call) {
/// use rda_voice::Song;
/// use rda_voice::input::Ffmpeg;
///
/// let song = Song::new("Ode to Joy", || async {
///     Ffmpeg::new().open_file("songs/ode.wma").await
/// });
/// call.queue().push(song);
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Ffmpeg {
    program: PathBuf,
    input_args: Vec<OsString>,
    output_args: Vec<OsString>,
    filters: Vec<String>,
    live: bool,
    start_timeout: Duration,
}

impl Default for Ffmpeg {
    fn default() -> Self {
        Self::new()
    }
}

impl Ffmpeg {
    /// The program `ffmpeg` from the `PATH`, without filters.
    pub fn new() -> Self {
        Self {
            program: "ffmpeg".into(),
            input_args: Vec::new(),
            output_args: Vec::new(),
            filters: Vec::new(),
            live: false,
            start_timeout: Duration::from_secs(15),
        }
    }

    /// Where the program is, if not in the `PATH`.
    #[must_use]
    pub fn program(mut self, path: impl Into<PathBuf>) -> Self {
        self.program = path.into();
        self
    }

    /// Adds an audio filter in FFmpeg's notation, such as `atempo=1.25`,
    /// `loudnorm` or `asetrate=60000,aresample=48000`. Several filters run
    /// in the order they were added.
    ///
    /// With a filter that changes the speed,
    /// [`TrackHandle::position`](crate::TrackHandle::position) counts what
    /// was heard, while seeking goes to a place in the input.
    #[must_use]
    pub fn filter(mut self, filter: impl Into<String>) -> Self {
        self.filters.push(filter.into());
        self
    }

    /// Adds arguments in front of `-i`, which tell FFmpeg how to read the
    /// input. One item is one argument: `["-reconnect", "1"]`.
    #[must_use]
    pub fn input_args<I>(mut self, args: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        self.input_args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Adds arguments behind the input, which tell FFmpeg what to make of
    /// it, such as `["-map", "0:a:1"]` for the second audio track. The
    /// format of the output is set after them. For filters, use
    /// [`filter`](Self::filter).
    #[must_use]
    pub fn output_args<I>(mut self, args: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        self.output_args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Marks what is opened as live, such as a radio station or a
    /// microphone: seeking in it is refused
    /// ([`SeekError::Unsupported`]) instead of starting the program again.
    #[must_use]
    pub fn live(mut self) -> Self {
        self.live = true;
        self
    }

    /// How long the first audio may take. Default 15 seconds.
    #[must_use]
    pub fn start_timeout(mut self, timeout: Duration) -> Self {
        self.start_timeout = timeout;
        self
    }

    /// Plays what `input` names, as it stands behind FFmpeg's `-i`: a link,
    /// or with [`input_args`](Self::input_args) a device or a generated
    /// sound. Never make it from something a user typed; see
    /// [Safety of links and files](Self#safety-of-links-and-files).
    ///
    /// # Errors
    ///
    /// [`InputError`] when FFmpeg is not installed, cannot play the input,
    /// or sends no audio in time. The text has FFmpeg's own message, which
    /// can name paths and links: meant for the log, not for users.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_voice::input::Ffmpeg;
    ///
    /// let radio = Ffmpeg::new()
    ///     .live()
    ///     .input_args(["-reconnect", "1", "-reconnect_streamed", "1"]);
    /// call.play(radio.open("https://radio.example.com/live.ogg").await?);
    /// # Ok(()) }
    /// ```
    pub async fn open(&self, input: impl Into<OsString>) -> Result<Input, InputError> {
        self.start(Source::Named(input.into())).await
    }

    /// Plays the file at `path`, whose name is taken as it is, also when it
    /// looks like a link. Never make the path from something a user typed.
    ///
    /// # Errors
    ///
    /// As for [`open`](Self::open).
    pub async fn open_file(&self, path: impl AsRef<Path>) -> Result<Input, InputError> {
        let mut name = OsString::from("file:");
        name.push(path.as_ref());
        self.start(Source::Named(name)).await
    }

    /// Plays the file `data`, also one from a user. FFmpeg gets it through a
    /// pipe and may open nothing else, whatever the file says.
    ///
    /// Some files cannot be read from front to back, such as MP4 files with
    /// their index at the end; those only play with
    /// [`open_file`](Self::open_file).
    ///
    /// # Errors
    ///
    /// As for [`open`](Self::open).
    pub async fn open_bytes(&self, data: impl Into<Arc<[u8]>>) -> Result<Input, InputError> {
        self.start(Source::Bytes(data.into())).await
    }

    /// Plays what `reader` returns, for example the output of another
    /// program. It is read on a thread of its own and may block. It cannot
    /// seek.
    ///
    /// When the track ends early, `reader` is dropped once its running read
    /// returns.
    ///
    /// # Errors
    ///
    /// As for [`open`](Self::open).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use std::process::{Command, Stdio};
    /// use rda_voice::input::Ffmpeg;
    ///
    /// let mut speech = Command::new("espeak-ng")
    ///     .args(["--stdout", "Good evening"])
    ///     .stdout(Stdio::piped())
    ///     .spawn()?;
    /// let output = speech.stdout.take().ok_or("no output")?;
    /// call.play(Ffmpeg::new().open_reader(output).await?);
    /// # Ok(()) }
    /// ```
    pub async fn open_reader(
        &self,
        reader: impl Read + Send + 'static,
    ) -> Result<Input, InputError> {
        self.start(Source::Reader(Some(Box::new(reader)))).await
    }

    async fn start(&self, source: Source) -> Result<Input, InputError> {
        let can_seek = !self.live && !matches!(source, Source::Reader(_));
        let slot = Arc::new(Slot::default());
        // Ends the process when this future is dropped.
        let guard = Guard(Arc::clone(&slot));
        let settings = self.clone();
        let ahead = crate::queue::open(move || {
            let mut producer = Producer {
                settings,
                source,
                slot,
                running: None,
                buffer: vec![0; BLOCK * SAMPLE],
            };
            producer.start(Duration::ZERO)?;
            let mut ahead = Ahead::start(producer, can_seek)?;
            ahead.wait()?;
            Ok(ahead)
        });
        let ahead = tokio::select! {
            ahead = ahead => ahead?,
            () = RealClock::new().sleep(self.start_timeout) => {
                return Err(InputError::new("FFmpeg sent no audio in time"));
            }
        };
        Ok(Input::pcm(Playing {
            _guard: guard,
            ahead,
        }))
    }

    /// The program's arguments to play `input` from `position` on.
    fn args(&self, source: &Source, position: Duration) -> Vec<OsString> {
        let fixed = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
        let mut args = fixed(&["-nostdin", "-hide_banner", "-loglevel", "error"]);
        let input = match source {
            Source::Named(name) => name.as_os_str(),
            Source::Bytes(_) | Source::Reader(_) => {
                // A playlist could name other files and links.
                args.extend(fixed(&["-protocol_whitelist", "pipe"]));
                OsStr::new("pipe:0")
            }
        };
        args.extend_from_slice(&self.input_args);
        if !position.is_zero() {
            args.push("-ss".into());
            args.push(format!("{:.3}", position.as_secs_f64()).into());
        }
        args.push("-i".into());
        args.push(input.into());
        // Only the sound of a video.
        args.extend(fixed(&["-vn", "-sn", "-dn"]));
        if !self.filters.is_empty() {
            args.push("-af".into());
            args.push(self.filters.join(",").into());
        }
        args.extend_from_slice(&self.output_args);
        args.extend(fixed(&[
            "-f", "f32le", "-ar", "48000", "-ac", "2", "pipe:1",
        ]));
        args
    }
}

/// Where the audio comes from.
enum Source {
    Named(OsString),
    Bytes(Arc<[u8]>),
    /// `None` once it is being read.
    Reader(Option<Box<dyn Read + Send>>),
}

/// The process, shared so that the mixer's side can end it while the
/// producer waits for its output.
#[derive(Default)]
struct Slot(Mutex<State>);

#[derive(Default)]
struct State {
    child: Option<Child>,
    /// Nobody listens any more: no process may start.
    closed: bool,
}

impl Slot {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the process, if there is one, and waits for its end.
    fn end(&self) {
        let child = self.state().child.take();
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Ends the process when it is dropped. The producer's thread waits for
/// that end, not the thread that drops this.
struct Guard(Arc<Slot>);

impl Drop for Guard {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.closed = true;
        if let Some(child) = &mut state.child {
            let _ = child.kill();
        }
    }
}

/// The source a track plays.
struct Playing {
    /// Dropped first: the producer may be waiting for the process.
    _guard: Guard,
    ahead: Ahead,
}

impl PcmSource for Playing {
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        self.ahead.read(samples)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.ahead.seek(position)
    }

    fn underruns(&self) -> u64 {
        self.ahead.underruns()
    }
}

/// A running process, without its [`Child`].
struct Running {
    output: ChildStdout,
    /// Returns the end of the error output.
    errors: JoinHandle<String>,
    /// Bytes of a cut sample at the start of the buffer.
    rest: usize,
}

/// Reads the samples FFmpeg writes.
struct Producer {
    settings: Ffmpeg,
    source: Source,
    slot: Arc<Slot>,
    running: Option<Running>,
    buffer: Vec<u8>,
}

impl fmt::Debug for Producer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Producer").finish_non_exhaustive()
    }
}

impl Producer {
    /// Starts the process at `position`, unless the track is gone.
    fn start(&mut self, position: Duration) -> Result<(), InputError> {
        if self.slot.state().closed {
            return Ok(());
        }
        let settings = &self.settings;
        let mut command = Command::new(&settings.program);
        command
            .args(settings.args(&self.source, position))
            .stdin(match self.source {
                Source::Named(_) => Stdio::null(),
                Source::Bytes(_) | Source::Reader(_) => Stdio::piped(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console window next to a bot without one.
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().map_err(|error| {
            let program = settings.program.display();
            let message = if error.kind() == io::ErrorKind::NotFound {
                format!(
                    "`{program}` was not found: install FFmpeg, or say where it is with \
                     `Ffmpeg::program`"
                )
            } else {
                format!("cannot start `{program}`: {error}")
            };
            InputError::with_source(message, error)
        })?;
        let (input, output, errors) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take());
        {
            let mut state = self.slot.state();
            // The track may have ended meanwhile.
            if state.closed {
                let _ = child.kill();
            }
            state.child = Some(child);
        }
        let (Some(output), Some(errors)) = (output, errors) else {
            return Err(InputError::new("FFmpeg has no output"));
        };
        if let Some(mut input) = input {
            // Fails when FFmpeg has read enough or has ended.
            let feed: Box<dyn FnOnce() + Send> = match &mut self.source {
                Source::Named(_) => Box::new(|| {}),
                Source::Bytes(data) => {
                    let data = Arc::clone(data);
                    Box::new(move || drop(input.write_all(&data)))
                }
                Source::Reader(reader) => {
                    let Some(mut reader) = reader.take() else {
                        return Err(InputError::new("the input can be read only once"));
                    };
                    Box::new(move || drop(io::copy(&mut reader, &mut input)))
                }
            };
            helper(feed)?;
        }
        self.running = Some(Running {
            output,
            errors: helper(move || tail(errors))?,
            rest: 0,
        });
        Ok(())
    }

    /// The process has written everything: how did it end?
    fn finish(&mut self) -> Result<(), InputError> {
        let Some(Running { output, errors, .. }) = self.running.take() else {
            return Ok(());
        };
        drop(output);
        let child = self.slot.state().child.take();
        let status = match child {
            Some(mut child) => child.wait().map_err(|error| {
                InputError::with_source(format!("FFmpeg cannot be watched: {error}"), error)
            })?,
            None => return Ok(()),
        };
        let errors = errors.join().unwrap_or_default();
        if status.success() {
            if !errors.is_empty() {
                tracing::debug!(%errors, "FFmpeg reported problems");
            }
            return Ok(());
        }
        // The last lines say what followed from the first one.
        let reason = errors.lines().find(|line| !line.trim().is_empty());
        Err(InputError::new(match reason {
            Some(reason) => format!("FFmpeg cannot play this: {}", reason.trim()),
            None => format!("FFmpeg failed ({status})"),
        }))
    }
}

/// Runs `work` on a thread of its own.
fn helper<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<JoinHandle<T>, InputError> {
    std::thread::Builder::new()
        .name("rda-voice-ffmpeg".to_owned())
        .spawn(work)
        .map_err(|error| {
            InputError::with_source(format!("cannot start a thread for FFmpeg: {error}"), error)
        })
}

/// Reads to the end and returns the last part.
fn tail(mut errors: impl Read) -> String {
    let mut kept = Vec::new();
    let mut piece = [0; 512];
    while let Ok(count @ 1..) = errors.read(&mut piece) {
        kept.extend_from_slice(&piece[..count]);
        let surplus = kept.len().saturating_sub(ERRORS);
        kept.drain(..surplus);
    }
    String::from_utf8_lossy(&kept).trim().to_owned()
}

impl Produce for Producer {
    type Unit = f32;

    fn next(&mut self, output: &mut Vec<f32>) -> Result<bool, InputError> {
        if self.slot.state().closed {
            // Ended here, whatever still writes: the program may be one that
            // only starts FFmpeg, as those of some package managers, and
            // ending it leaves the real one running. Without a reader, that
            // ends at its next write.
            self.running = None;
            self.slot.end();
            return Ok(false);
        }
        let Some(running) = &mut self.running else {
            return Ok(false);
        };
        let count = match running.output.read(&mut self.buffer[running.rest..]) {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(true),
            Err(error) => {
                return Err(InputError::new(format!(
                    "FFmpeg's audio broke off: {error}"
                )));
            }
        };
        if count == 0 {
            // Whole pairs only.
            output.truncate(output.len() / 2 * 2);
            return self.finish().map(|()| false);
        }
        let filled = running.rest + count;
        let (samples, rest) = self.buffer[..filled].as_chunks::<SAMPLE>();
        output.extend(samples.iter().map(|bytes| {
            let sample = f32::from_le_bytes(*bytes);
            // Filters can make anything.
            if sample.is_finite() {
                sample.clamp(-LOUDEST, LOUDEST)
            } else {
                0.0
            }
        }));
        running.rest = rest.len();
        self.buffer.copy_within(filled - running.rest..filled, 0);
        Ok(true)
    }

    fn seek(&mut self, position: Duration) -> Result<bool, InputError> {
        self.slot.end();
        self.running = None;
        self.start(position).map(|()| true)
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        self.slot.end();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputKind;

    /// Whether the machine has FFmpeg; tests that need it pass without it,
    /// but not on CI, where it is installed and a skipped test would hide
    /// that it no longer is.
    fn installed() -> bool {
        let installed = Command::new("ffmpeg").arg("-version").output().is_ok();
        assert!(
            installed || std::env::var_os("CI").is_none(),
            "install FFmpeg on this runner: its tests did not run"
        );
        installed
    }

    fn source(input: Input) -> Box<dyn PcmSource> {
        match input.kind {
            InputKind::Pcm(source) => source,
            InputKind::Opus(_) => panic!("FFmpeg makes samples"),
        }
    }

    /// Plays to the end, waiting for the process instead of playing silence.
    fn play(source: &mut dyn PcmSource) -> Result<Vec<f32>, InputError> {
        let mut all = Vec::new();
        let mut frame = [0.0; BLOCK];
        loop {
            let count = source.read(&mut frame)?;
            if count == 0 {
                return Ok(all);
            }
            if count == BLOCK && frame.iter().all(|sample| *sample == 0.0) {
                std::thread::yield_now();
                continue;
            }
            all.extend_from_slice(&frame[..count]);
        }
    }

    fn seconds(samples: &[f32]) -> f64 {
        samples.len() as f64 / 96_000.0
    }

    const TONE: &[u8] = include_bytes!("testdata/tone.flac");

    #[test]
    fn arguments_are_passed_on_one_by_one() {
        let ffmpeg = Ffmpeg::new()
            .input_args(["-re"])
            .filter("atempo=2")
            .filter("loudnorm")
            .output_args(["-t", "3"]);
        let args = ffmpeg.args(
            &Source::Named("a song; rm -rf.mp3".into()),
            Duration::from_millis(61_500),
        );
        assert_eq!(
            args.join(OsStr::new("|")),
            "-nostdin|-hide_banner|-loglevel|error|-re|-ss|61.500|-i|a song; rm -rf.mp3|-vn|-sn|\
             -dn|-af|atempo=2,loudnorm|-t|3|-f|f32le|-ar|48000|-ac|2|pipe:1"
        );
        let args = ffmpeg.args(&Source::Bytes(Arc::default()), Duration::ZERO);
        let args = args.join(OsStr::new("|")).into_string().unwrap();
        assert!(
            args.contains("|-protocol_whitelist|pipe|-re|-i|pipe:0|"),
            "{args}"
        );
    }

    #[tokio::test]
    async fn a_missing_program_says_what_to_do() {
        let ffmpeg = Ffmpeg::new().program("no-such-ffmpeg-here");
        let error = ffmpeg.open_file("song.mp3").await.unwrap_err();
        assert!(error.to_string().contains("install FFmpeg"), "{error}");
    }

    #[tokio::test]
    async fn plays_files_bytes_and_readers() {
        if !installed() {
            return;
        }
        let ffmpeg = Ffmpeg::new();
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/input/testdata/tone.flac");
        for input in [
            ffmpeg.open_file(path).await.unwrap(),
            ffmpeg.open_bytes(TONE).await.unwrap(),
            ffmpeg.open_reader(TONE).await.unwrap(),
        ] {
            let samples = play(&mut *source(input)).unwrap();
            assert!(
                (0.99..1.01).contains(&seconds(&samples)),
                "{}",
                samples.len()
            );
            let peak = samples.iter().fold(0.0, |peak: f32, s| peak.max(s.abs()));
            assert!((0.3..0.6).contains(&peak), "{peak}");
        }
    }

    #[tokio::test]
    async fn seeks_by_starting_again_and_filters() {
        if !installed() {
            return;
        }
        let ffmpeg = Ffmpeg::new().filter("atempo=2");
        let mut song = source(ffmpeg.open_bytes(TONE).await.unwrap());
        let samples = play(&mut *song).unwrap();
        assert!((0.45..0.55).contains(&seconds(&samples)));
        // After its end, and twice in a row.
        song.seek(Duration::from_millis(100)).unwrap();
        song.seek(Duration::from_millis(600)).unwrap();
        let samples = play(&mut *song).unwrap();
        assert!((0.15..0.25).contains(&seconds(&samples)));
        song.seek(Duration::from_secs(60)).unwrap();
        assert!(play(&mut *song).unwrap().is_empty());

        let mut once = source(Ffmpeg::new().open_reader(TONE).await.unwrap());
        assert_eq!(once.seek(Duration::ZERO), Err(SeekError::Unsupported));
        let mut live = source(Ffmpeg::new().live().open_bytes(TONE).await.unwrap());
        assert_eq!(live.seek(Duration::ZERO), Err(SeekError::Unsupported));
    }

    #[tokio::test]
    async fn failures_carry_the_reason() {
        if !installed() {
            return;
        }
        let error = Ffmpeg::new().open_file("no-such-song.mp3").await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("No such file"), "{error}");
        let error = Ffmpeg::new().open_bytes(*b"<html>not found</html>").await;
        assert!(error.is_err());
        // A playlist cannot make it open other files.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/input/testdata/tone.aac");
        let path = path.to_string_lossy().replace('\\', "/");
        let playlist =
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nfile:{path}\n#EXT-X-ENDLIST\n");
        let error = Ffmpeg::new().open_bytes(playlist.into_bytes()).await;
        assert!(error.is_err());
    }

    #[tokio::test]
    async fn dropping_the_track_ends_an_endless_process() {
        if !installed() {
            return;
        }
        let ffmpeg = Ffmpeg::new().live().input_args(["-f", "lavfi"]);
        let input = ffmpeg.open("sine=frequency=440").await.unwrap();
        let InputKind::Pcm(playing) = input.kind else {
            panic!("FFmpeg makes samples");
        };
        drop(playing);

        // The same with a view of the process.
        ends_with_its_track(ffmpeg);
    }

    /// Plays a sound without an end, and drops the track.
    fn ends_with_its_track(ffmpeg: Ffmpeg) {
        let slot = Arc::new(Slot::default());
        let mut producer = Producer {
            settings: ffmpeg,
            source: Source::Named("sine=frequency=440".into()),
            slot: Arc::clone(&slot),
            running: None,
            buffer: vec![0; BLOCK * SAMPLE],
        };
        // What is still in the pipe may come, and then the end.
        let to_the_end = |producer: &mut Producer| {
            let mut samples = Vec::new();
            for _ in 0..2_000 {
                samples.clear();
                if !matches!(producer.next(&mut samples), Ok(true)) {
                    return;
                }
            }
            panic!("the process outlives its track");
        };
        producer.start(Duration::ZERO).unwrap();
        assert!(producer.next(&mut Vec::new()).unwrap());
        drop(Guard(Arc::clone(&slot)));
        to_the_end(&mut producer);
        assert!(slot.state().child.is_none(), "the process was waited for");
        // Nothing starts for a track that is gone.
        producer.start(Duration::ZERO).unwrap();
        to_the_end(&mut producer);
        assert!(slot.state().child.is_none(), "nothing started");
    }

    /// Package managers put a small program in front of FFmpeg that starts
    /// the real one. Ending it does not end the other.
    #[test]
    fn a_process_behind_another_one_ends_with_the_track() {
        if !installed() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("rda-ffmpeg-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (name, script) = if cfg!(windows) {
            ("front.cmd", "@ffmpeg %*\r\n")
        } else {
            ("front.sh", "#!/bin/sh\nffmpeg \"$@\" &\nwait\n")
        };
        let front = folder.join(name);
        std::fs::write(&front, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&front, mode).unwrap();
        }
        let ffmpeg = Ffmpeg::new().program(&front).input_args(["-f", "lavfi"]);
        ends_with_its_track(ffmpeg);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[tokio::test]
    async fn a_source_that_sends_nothing_is_given_up() {
        if !installed() {
            return;
        }
        let (reader, writer) = io::pipe().unwrap();
        let ffmpeg = Ffmpeg::new().start_timeout(Duration::from_millis(300));
        let error = ffmpeg.open_reader(reader).await.unwrap_err();
        assert!(error.to_string().contains("in time"), "{error}");
        drop(writer);
    }
}
