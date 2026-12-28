//! Songs that play one after the other: a call's [`Queue`].
//!
//! [`Call::queue`](crate::Call::queue) returns the queue of a call. Push
//! [`Song`]s to it; the queue plays them in order and loads each one while
//! the song before it plays. It can skip, shuffle and repeat, and it
//! reports what it does as call events
//! ([`CallEvent::SongStart`], [`SongFailed`](CallEvent::SongFailed) and
//! [`QueueEnd`](CallEvent::QueueEnd)).
//!
//! The queue is one voice of the call: tracks started with
//! [`Call::play`](crate::Call::play), such as a sound effect, are mixed
//! over it.
//!
//! # Examples
//!
//! ```no_run
//! # async fn example(call: rda_voice::Call) {
//! use rda_voice::CallEvent;
//! use rda_voice::queue::{Repeat, Song};
//!
//! let queue = call.queue();
//! let mut events = call.events();
//! queue.push(Song::file("Ode to Joy", "ode.mp3"));
//! queue.push(Song::file("The Blue Danube", "danube.flac"));
//! queue.set_repeat(Repeat::Queue);
//!
//! while let Some(event) = events.next().await {
//!     if let CallEvent::SongStart { song, .. } = event {
//!         println!("now playing {}", song.title());
//!     }
//! }
//! # }
//! ```

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe};
#[cfg(feature = "decode")]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_model::id::UserId;
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinSet;

use crate::call::{Audio, CallEvent, CallState, Start};
#[cfg(feature = "decode")]
use crate::input::Metadata;
use crate::input::{Input, InputError};
use crate::pacer::FRAME;
use crate::track::{TrackEnd, TrackHandle, gain};

/// Unwind safe because [`CallEvent`] is, which carries songs: a loader that
/// panicked is only ever called again from the start.
type Load = dyn Fn() -> BoxFuture<'static, Result<Input, InputError>>
    + Send
    + Sync
    + UnwindSafe
    + RefUnwindSafe;

/// Something a [`Queue`] plays: a title and how to load its audio. Cheap to
/// clone.
///
/// The audio is loaded while the song before it plays, and again each time
/// it repeats, so a long queue takes little memory. Two songs are equal when
/// one is a clone of the other.
#[derive(Clone)]
pub struct Song(Arc<Inner>);

#[derive(Clone)]
struct Inner {
    title: String,
    artist: Option<String>,
    requested_by: Option<UserId>,
    duration: Option<Duration>,
    key: Option<String>,
    /// Where it starts when it is played next.
    start: Duration,
    load: Arc<Load>,
}

impl PartialEq for Song {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Song {}

impl fmt::Debug for Song {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Song")
            .field("title", &self.0.title)
            .field("artist", &self.0.artist)
            .field("requested_by", &self.0.requested_by)
            .field("duration", &self.0.duration)
            .finish_non_exhaustive()
    }
}

impl Song {
    /// A song whose audio `load` makes. It runs on the application's
    /// runtime each time the song starts, so it may wait, for a download
    /// for example, but must not block. When it fails or panics, the queue
    /// reports [`CallEvent::SongFailed`] and goes on with the next song.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_voice::input::{self, Input};
    /// use rda_voice::queue::Song;
    ///
    /// let silence = Song::new("Silence", || async {
    ///     Ok(Input::from(input::frames(vec![[0xF8, 0xFF, 0xFE]; 50])))
    /// });
    /// assert_eq!(silence.title(), "Silence");
    /// ```
    pub fn new<F, Fut>(title: impl Into<String>, load: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Input, InputError>> + Send + 'static,
    {
        let load = AssertUnwindSafe(load);
        Self(Arc::new(Inner {
            title: title.into(),
            artist: None,
            requested_by: None,
            duration: None,
            key: None,
            start: Duration::ZERO,
            load: Arc::new(move || {
                // The whole wrapper, not only the closure in it.
                let load = &load;
                Box::pin((load.0)())
            }),
        }))
    }

    /// A song from the audio file `data`, kept in memory. See
    /// [`Input::bytes`] for the formats.
    pub fn bytes(title: impl Into<String>, data: impl Into<Arc<[u8]>>) -> Self {
        let data = data.into();
        Self::new(title, move || {
            let data = Arc::clone(&data);
            open(move || Input::bytes(&*data))
        })
    }

    /// A song from the audio file at `path`, opened shortly before it plays
    /// and read while it does. See [`Input::file`] for the formats.
    ///
    /// Never make `path` from something a user typed: it can name any
    /// file the bot can read. Let users pick from a list instead.
    pub fn file(title: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self::new(title, move || {
            let path = path.clone();
            open(move || Input::file(path))
        })
    }

    /// A song from a link, downloaded with `fetcher` shortly before it plays.
    /// See [`Input::url`] for what can be played and what the fetcher
    /// protects from.
    #[cfg(feature = "url")]
    pub fn url(
        title: impl Into<String>,
        fetcher: &rda_http::fetch::Fetcher,
        url: impl Into<String>,
    ) -> Self {
        let (fetcher, url) = (fetcher.clone(), url.into());
        Self::new(title, move || {
            let (fetcher, url) = (fetcher.clone(), url.clone());
            async move { Input::url(&fetcher, &url).await }
        })
    }

    /// A song from a radio stream; see [`Input::stream`]. It plays until the
    /// station ends it or it is skipped.
    #[cfg(all(feature = "decode", feature = "url"))]
    pub fn stream(
        title: impl Into<String>,
        fetcher: &rda_http::fetch::Fetcher,
        url: impl Into<String>,
    ) -> Self {
        let (fetcher, url) = (fetcher.clone(), url.into());
        Self::new(title, move || {
            let (fetcher, url) = (fetcher.clone(), url.clone());
            async move { Input::stream(&fetcher, &url).await }
        })
    }

    /// Like [`file`](Self::file), but reads the file now for its title,
    /// artist and length ([`Metadata`]). Without a title in it, the song is
    /// named after the file.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the file cannot be read or is no audio file.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_voice::Song;
    ///
    /// let song = Song::open_file("music/ode.mp3").await?;
    /// println!("{} by {}", song.title(), song.artist().unwrap_or("someone"));
    /// call.queue().push(song);
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "decode")]
    pub async fn open_file(path: impl Into<PathBuf>) -> Result<Self, InputError> {
        let path = path.into();
        let name = path.file_stem().map(|name| name.to_string_lossy());
        let title = name.unwrap_or_default().into_owned();
        let song = Self::file(title, path.clone());
        let about = open(move || Metadata::read(read_file(&path)?)).await?;
        Ok(song.with_metadata(&about))
    }

    /// Like [`bytes`](Self::bytes), with the title, artist and length the
    /// file names ([`Metadata`]), and `title` if it names none.
    ///
    /// # Errors
    ///
    /// [`InputError`] when `data` is no audio file.
    #[cfg(feature = "decode")]
    pub async fn open_bytes(
        title: impl Into<String>,
        data: impl Into<Arc<[u8]>>,
    ) -> Result<Self, InputError> {
        let (title, data) = (title.into(), data.into());
        let song = Self::bytes(title, Arc::clone(&data));
        let about = open(move || Metadata::read(data)).await?;
        Ok(song.with_metadata(&about))
    }

    /// Like [`url`](Self::url), but downloads the file now for its title,
    /// artist and length ([`Metadata`]), and again shortly before it plays:
    /// a waiting song takes no memory. Without a title in it, the song is
    /// named after the file in the link.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the policy forbids the link, the download fails,
    /// or the file is no audio. Its text can be shown to users.
    #[cfg(all(feature = "decode", feature = "url"))]
    pub async fn open_url(
        fetcher: &rda_http::fetch::Fetcher,
        url: impl Into<String>,
    ) -> Result<Self, InputError> {
        let url = url.into();
        let data = fetcher
            .get(&url)
            .await
            .map_err(|error| InputError::new(error.to_string()))?;
        let about = open(move || Metadata::read(data)).await?;
        let title = name_in(&url).to_owned();
        Ok(Self::url(title, fetcher, url).with_metadata(&about))
    }

    /// Takes over the title, the artist and the length from `metadata`, as
    /// far as it has them.
    #[cfg(feature = "decode")]
    #[must_use]
    pub fn with_metadata(mut self, metadata: &Metadata) -> Self {
        let inner = self.inner();
        if let Some(title) = &metadata.title {
            inner.title.clone_from(title);
        }
        if metadata.artist.is_some() {
            inner.artist.clone_from(&metadata.artist);
        }
        inner.duration = metadata.duration.or(inner.duration);
        self
    }

    /// Notes who made the song, to show it.
    #[must_use]
    pub fn with_artist(mut self, artist: impl Into<String>) -> Self {
        self.inner().artist = Some(artist.into());
        self
    }

    /// Notes who asked for the song.
    #[must_use]
    pub fn requested_by(mut self, user: UserId) -> Self {
        self.inner().requested_by = Some(user);
        self
    }

    /// Notes how long the song plays, to show it. The queue uses it to
    /// [blend songs](Queue::set_crossfade) when the audio itself does not
    /// tell its length.
    #[must_use]
    pub fn with_duration(mut self, duration: Duration) -> Self {
        self.inner().duration = Some(duration);
        self
    }

    fn inner(&mut self) -> &mut Inner {
        Arc::make_mut(&mut self.0)
    }

    /// Adds a text of your own that says which song this is: its link, its
    /// file or its row in a database. The queue does not use it; it is for
    /// [`key`](Self::key), to save the queue's songs and make them again
    /// after a restart.
    #[must_use]
    pub fn with_key(mut self, key: impl Into<String>) -> Self {
        Arc::make_mut(&mut self.0).key = Some(key.into());
        self
    }

    /// Starts the song at `position` instead of its beginning, for example
    /// to go on where a restart interrupted it. When it repeats, it plays
    /// from its beginning.
    ///
    /// Audio that cannot be sought, such as a radio stream, starts where it
    /// always does.
    #[must_use]
    pub fn start_at(mut self, position: Duration) -> Self {
        Arc::make_mut(&mut self.0).start = position;
        self
    }

    /// The title.
    pub fn title(&self) -> &str {
        &self.0.title
    }

    /// Who made the song, if that is known.
    pub fn artist(&self) -> Option<&str> {
        self.0.artist.as_deref()
    }

    /// Who asked for the song, if that was noted.
    pub fn requester(&self) -> Option<UserId> {
        self.0.requested_by
    }

    /// How long the song plays, if that was noted.
    pub fn duration(&self) -> Option<Duration> {
        self.0.duration
    }

    /// Your own text for the song, from [`with_key`](Self::with_key).
    pub fn key(&self) -> Option<&str> {
        self.0.key.as_deref()
    }

    /// The song for its next time: from the beginning.
    fn rewound(self) -> Self {
        if self.0.start.is_zero() {
            self
        } else {
            self.start_at(Duration::ZERO)
        }
    }

    /// Whether audio loaded for `other` is this song's.
    fn has_audio_of(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0.load, &other.0.load)
    }
}

#[cfg(feature = "decode")]
fn read_file(path: &Path) -> Result<Vec<u8>, InputError> {
    std::fs::read(path)
        .map_err(|error| InputError::new(format!("cannot read {}: {error}", path.display())))
}

/// The name of the file a link leads to, without its extension.
#[cfg(all(feature = "decode", feature = "url"))]
fn name_in(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let (_, path) = path.split_once("://").unwrap_or(("", path));
    let file = path.split_once('/').map_or("", |(_, path)| path);
    let file = file.rsplit('/').next().unwrap_or_default();
    match file.rsplit_once('.').map_or(file, |(name, _)| name) {
        "" => "Unknown title",
        name => name,
    }
}

/// Opens an audio file on a blocking thread. A reader that panics on a broken
/// file is an error like any other.
pub(crate) async fn open<T: Send + 'static>(
    open: impl FnOnce() -> Result<T, InputError> + Send + 'static,
) -> Result<T, InputError> {
    tokio::task::spawn_blocking(open)
        .await
        .unwrap_or_else(|_| Err(InputError::new("the audio file could not be read")))
}

/// What a [`Queue`] does when a song has played to its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Repeat {
    /// Go on with the next song.
    #[default]
    Off,
    /// Play the same song again, until it is skipped.
    Song,
    /// Put the song at the end of the queue. Skipped songs stay in the
    /// queue as well.
    Queue,
}

/// A call's queue of songs; cheap to clone. See the [module](self).
///
/// A song that ends in any way makes room for the next one, also when its
/// track is stopped or faded out through [`track`](Self::track). Use
/// [`stop`](Self::stop) to stop the music. The next song is loaded while the
/// current one plays, so it follows without a pause; after a skip or a
/// change of the order it may take a moment. With
/// [`set_crossfade`](Self::set_crossfade) songs blend into each other.
///
/// Commands do nothing once the call has ended.
#[derive(Clone)]
pub struct Queue {
    shared: Arc<Shared>,
}

struct Shared {
    audio: Audio,
    events: broadcast::Sender<CallEvent>,
    state: Mutex<State>,
    /// Wakes the queue's task after a change of the state.
    changed: Notify,
}

struct State {
    upcoming: VecDeque<Song>,
    current: Option<Current>,
    repeat: Repeat,
    paused: bool,
    volume: f32,
    #[cfg(feature = "mixer")]
    equalizer: crate::Equalizer,
    /// How long songs blend into each other.
    crossfade: Duration,
    /// The song before the current one, while it fades out.
    leaving: Option<TrackHandle>,
    /// The call has ended.
    ended: bool,
}

struct Current {
    song: Song,
    /// `None` while the song is loaded.
    track: Option<TrackHandle>,
    fate: Fate,
}

/// What happens to the current song.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fate {
    Play,
    /// It was skipped.
    Skip,
    /// It was taken out of the queue.
    Drop,
    /// Another track took over the call before it started: it waits as the
    /// next song.
    Wait,
}

impl fmt::Debug for Queue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.shared.state();
        f.debug_struct("Queue")
            .field("current", &state.current.as_ref().map(|now| &now.song))
            .field("upcoming", &state.upcoming)
            .field("repeat", &state.repeat)
            .field("paused", &state.paused)
            .finish_non_exhaustive()
    }
}

impl Queue {
    /// Adds a song at the end and returns how many songs come before it:
    /// 0 when it plays right away, or as soon as a
    /// [paused](Self::is_paused) queue goes on.
    pub fn push(&self, song: Song) -> usize {
        self.add(|state| {
            state.upcoming.push_back(song);
            state.upcoming.len() - 1 + usize::from(state.current.is_some())
        })
    }

    /// Adds several songs at the end, in order.
    pub fn extend(&self, songs: impl IntoIterator<Item = Song>) {
        // Collected first: the iterator may use the queue itself.
        let songs: Vec<Song> = songs.into_iter().collect();
        self.add(|state| {
            state.upcoming.extend(songs);
            0
        });
    }

    /// Adds a song that plays after the current one.
    pub fn push_next(&self, song: Song) {
        self.add(|state| {
            state.upcoming.push_front(song);
            0
        });
    }

    fn add(&self, add: impl FnOnce(&mut State) -> usize) -> usize {
        let mut state = self.shared.state();
        if state.ended {
            return 0;
        }
        let ahead = add(&mut state);
        drop(state);
        self.shared.changed.notify_one();
        ahead
    }

    /// Ends the current song and goes on with the next one, also while the
    /// queue is paused or repeats the song. Returns the skipped song, or
    /// `None` when nothing was playing.
    pub fn skip(&self) -> Option<Song> {
        let mut state = self.shared.state();
        state.paused = false;
        let skipped = state.end_current(Fate::Skip);
        drop(state);
        self.shared.changed.notify_one();
        skipped
    }

    /// Ends the current song and removes the others. The queue can be used
    /// again right away.
    pub fn stop(&self) {
        let mut state = self.shared.state();
        state.paused = false;
        state.upcoming.clear();
        state.end_current(Fate::Drop);
        drop(state);
        self.shared.changed.notify_one();
    }

    /// Pauses the current song; the queue does not go on until
    /// [`resume`](Self::resume) or [`skip`](Self::skip).
    pub fn pause(&self) {
        self.set_paused(true);
    }

    /// Resumes the current song, or starts the next one.
    pub fn resume(&self) {
        self.set_paused(false);
    }

    fn set_paused(&self, paused: bool) {
        let mut state = self.shared.state();
        state.paused = paused;
        for track in state.track().into_iter().chain(&state.leaving) {
            if paused {
                track.pause();
            } else {
                track.resume();
            }
        }
        drop(state);
        self.shared.changed.notify_one();
    }

    /// Whether the queue is paused: by [`pause`](Self::pause), or because
    /// songs wait since [`Call::play_only`](crate::Call::play_only) took over.
    /// A pause of the [whole call](crate::Call::pause) is not included.
    pub fn is_paused(&self) -> bool {
        self.shared.state().paused
    }

    /// Sets the volume of the current song and of every later one; see
    /// [`TrackHandle::set_volume`].
    pub fn set_volume(&self, volume: f32) {
        let mut state = self.shared.state();
        state.volume = gain(volume);
        if let Some(track) = state.track() {
            track.set_volume(volume);
        }
    }

    /// The volume songs start with.
    pub fn volume(&self) -> f32 {
        self.shared.state().volume
    }

    /// Changes how the current song and every later one sound, for example
    /// with more bass; see [`TrackHandle::set_equalizer`]. A flat equalizer
    /// turns it off.
    #[cfg(feature = "mixer")]
    pub fn set_equalizer(&self, equalizer: crate::Equalizer) {
        let mut state = self.shared.state();
        if let Some(track) = state.track() {
            track.set_equalizer(&equalizer);
        }
        state.equalizer = equalizer;
    }

    /// The equalizer of the queue's songs.
    #[cfg(feature = "mixer")]
    pub fn equalizer(&self) -> crate::Equalizer {
        self.shared.state().equalizer.clone()
    }

    /// Lets songs blend into each other: the next one starts this long
    /// before the current one ends, which fades out meanwhile. Off by
    /// default ([`Duration::ZERO`]).
    ///
    /// The next song is the [`current`](Self::current) one from the moment
    /// it starts; the track of the song before ends with
    /// [`TrackEnd::Stopped`] or [`TrackEnd::Finished`]. Songs shorter than
    /// twice this time blend over half their length.
    ///
    /// The queue must know how long the current song is. Audio files tell it
    /// ([`Input::duration`]); for your own sources, use
    /// [`Song::with_duration`]. Without a length, as with a radio stream, the
    /// next song starts after the end. So it does after
    /// [`skip`](Self::skip).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(call: rda_voice::Call) {
    /// use std::time::Duration;
    ///
    /// call.queue().set_crossfade(Duration::from_secs(5));
    /// # }
    /// ```
    #[cfg(feature = "mixer")]
    pub fn set_crossfade(&self, over: Duration) {
        self.shared.state().crossfade = over;
        self.shared.changed.notify_one();
    }

    /// How long songs blend into each other; zero when they do not.
    #[cfg(feature = "mixer")]
    pub fn crossfade(&self) -> Duration {
        self.shared.state().crossfade
    }

    /// Sets what happens when a song has played to its end.
    pub fn set_repeat(&self, repeat: Repeat) {
        self.shared.state().repeat = repeat;
        self.shared.changed.notify_one();
    }

    /// What happens when a song has played to its end.
    pub fn repeat(&self) -> Repeat {
        self.shared.state().repeat
    }

    /// Puts the waiting songs in a random order.
    pub fn shuffle(&self) {
        fastrand::shuffle(self.shared.state().upcoming.make_contiguous());
        self.shared.changed.notify_one();
    }

    /// Removes the waiting song at `index` (0 is the next one) and returns
    /// it, or `None` when there are not that many.
    pub fn remove(&self, index: usize) -> Option<Song> {
        let removed = self.shared.state().upcoming.remove(index);
        self.shared.changed.notify_one();
        removed
    }

    /// Puts `song` at `index` of the waiting songs (0 is the next one), or
    /// at the end when there are not that many.
    pub fn insert(&self, index: usize, song: Song) {
        self.add(|state| {
            let index = index.min(state.upcoming.len());
            state.upcoming.insert(index, song);
            0
        });
    }

    /// Moves the waiting song at `from` so that it is at `to` afterwards (0
    /// is the next one), or at the end when there are not that many. Returns
    /// the song, or `None` when no song waits at `from`.
    pub fn move_to(&self, from: usize, to: usize) -> Option<Song> {
        let mut state = self.shared.state();
        let song = state.upcoming.remove(from)?;
        let to = to.min(state.upcoming.len());
        state.upcoming.insert(to, song.clone());
        drop(state);
        self.shared.changed.notify_one();
        Some(song)
    }

    /// Removes the waiting songs; the current one plays on.
    pub fn clear(&self) {
        self.shared.state().upcoming.clear();
        self.shared.changed.notify_one();
    }

    /// The song that plays, is paused or is being loaded.
    pub fn current(&self) -> Option<Song> {
        let state = self.shared.state();
        state.current.as_ref().map(|now| now.song.clone())
    }

    /// The track of the current song, to seek in it, fade it or read its
    /// position. `None` when nothing plays or the song is still being
    /// loaded.
    pub fn track(&self) -> Option<TrackHandle> {
        self.shared.state().track().cloned()
    }

    /// The waiting songs, next first.
    pub fn upcoming(&self) -> Vec<Song> {
        self.shared.state().upcoming.iter().cloned().collect()
    }

    /// How many songs wait, without the current one.
    pub fn len(&self) -> usize {
        self.shared.state().upcoming.len()
    }

    /// Whether no song waits; the current one may still play.
    pub fn is_empty(&self) -> bool {
        self.shared.state().upcoming.is_empty()
    }

    /// Another track takes over the call: the current song ends and the
    /// others wait. Without others the queue is not paused, or a song pushed
    /// later would never start.
    pub(crate) fn interrupt(&self) {
        let mut state = self.shared.state();
        let waits = match &state.current {
            None if state.upcoming.is_empty() => return,
            None => true,
            // Not started yet, so it waits itself.
            Some(now) if now.track.is_none() && matches!(now.fate, Fate::Play | Fate::Wait) => true,
            Some(now) => {
                let comes_back = state.repeat == Repeat::Queue && now.fate != Fate::Drop;
                comes_back || !state.upcoming.is_empty()
            }
        };
        state.paused = waits;
        if state.track().is_none() {
            // Not started yet, so it waits with the others.
            state.end_current(Fate::Wait);
            drop(state);
            self.shared.changed.notify_one();
        }
    }
}

impl State {
    fn track(&self) -> Option<&TrackHandle> {
        self.current.as_ref()?.track.as_ref()
    }

    /// The song that plays when the current one has played to its end.
    fn following(&self) -> Option<Song> {
        let current = self.current.as_ref().map(|now| &now.song);
        match self.repeat {
            Repeat::Song => current.cloned(),
            Repeat::Queue => self.upcoming.front().or(current).cloned(),
            Repeat::Off => self.upcoming.front().cloned(),
        }
    }

    /// Makes the first waiting song the current one.
    fn advance(&mut self) -> Option<Song> {
        let song = self.upcoming.pop_front()?;
        self.current = Some(Current {
            song: song.clone(),
            track: None,
            fate: Fate::Play,
        });
        Some(song)
    }

    /// How long the current song, of this `length`, blends into the one in
    /// `ahead`; `None` when it does not, or not yet.
    fn blend(&self, track: &TrackHandle, length: Duration, ahead: &Loading) -> Option<Duration> {
        let Some(Ok(input)) = &ahead.result else {
            return None;
        };
        if track.repeats_left() > 0 {
            // This is not the end yet.
            return None;
        }
        let wanted = self
            .current
            .as_ref()
            .is_some_and(|now| now.fate == Fate::Play);
        if !wanted || self.paused || track.is_paused() || track.end().is_some() {
            return None;
        }
        let song = self
            .following()
            .filter(|next| next.has_audio_of(&ahead.song))?;
        // Never longer than half of what plays of either song, so that a song has come in
        // before it goes out; and it may be late because of the loading.
        let next = input.duration().or(ahead.song.duration());
        let next = next.map(|next| next.saturating_sub(song.0.start));
        let started = self.current.as_ref()?.song.0.start;
        let over = self
            .crossfade
            .min(length.saturating_sub(started) / 2)
            .min(next.map_or(Duration::MAX, |next| next / 2))
            .min(length.saturating_sub(track.position()));
        (over >= FRAME).then_some(over)
    }

    fn end_current(&mut self, fate: Fate) -> Option<Song> {
        if let Some(leaving) = self.leaving.take() {
            leaving.stop();
        }
        let current = self.current.as_mut()?;
        // A song already on its way out keeps its fate, unless it is
        // dropped now.
        let skipped = current.fate == Fate::Play;
        if skipped || fate == Fate::Drop {
            current.fate = fate;
        }
        if let Some(track) = &current.track {
            track.stop();
        }
        skipped.then(|| current.song.clone())
    }
}

/// How a song made room for the next one.
enum Watched {
    Ended(TrackEnd),
    /// The next song starts and fades in over this time.
    Blended(Song, Duration),
}

/// The audio of a song, being loaded or ready.
struct Loading {
    song: Song,
    /// Stops the task when it is dropped.
    task: JoinSet<Result<Input, InputError>>,
    result: Option<Result<Input, InputError>>,
}

impl Loading {
    fn start(song: &Song) -> Self {
        // In a task of its own, so that a panic does not end the queue.
        let mut task = JoinSet::new();
        let load = Arc::clone(&song.0.load);
        task.spawn(async move { load().await });
        Self {
            song: song.clone(),
            task,
            result: None,
        }
    }

    /// Returns when `result` is there; never when it already was.
    async fn wait(&mut self) {
        match self.task.join_next().await {
            Some(Ok(result)) => self.result = Some(result),
            Some(Err(_)) => {
                self.result = Some(Err(InputError::new("loading the song failed")));
            }
            None => std::future::pending().await,
        }
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Plays the songs one after the other.
    async fn play(&self) {
        let mut ahead: Option<Loading> = None;
        let mut blended = None;
        loop {
            let (song, fade_in) = match blended.take() {
                Some(blended) => blended,
                None => (self.next().await, Duration::ZERO),
            };
            // Only of use if the order did not change meanwhile.
            let loading = ahead.take().filter(|ahead| ahead.song.has_audio_of(&song));
            let loading = loading.unwrap_or_else(|| Loading::start(&song));
            let end = match self.load(loading).await {
                Some(Ok(input)) => match self.start(&song, input, fade_in) {
                    Some((track, length)) => {
                        let end = match self.watch(&track, length, &mut ahead).await {
                            Watched::Ended(end) => end,
                            Watched::Blended(next, over) => {
                                blended = Some((next, over));
                                continue;
                            }
                        };
                        // A song without audio would repeat in an endless
                        // loop.
                        if end == TrackEnd::Finished && track.position().is_zero() {
                            TrackEnd::Failed(InputError::new("the song has no audio"))
                        } else {
                            end
                        }
                    }
                    None => TrackEnd::Stopped,
                },
                Some(Err(error)) => TrackEnd::Failed(error),
                None => TrackEnd::Stopped,
            };
            self.finish(song, end);
        }
    }

    /// Waits for the end of the current song and meanwhile loads the one
    /// that comes after it into `ahead`. Shortly before the end of a song of
    /// this `length` it may start the next one already.
    async fn watch(
        &self,
        track: &TrackHandle,
        length: Option<Duration>,
        ahead: &mut Option<Loading>,
    ) -> Watched {
        loop {
            let following = self.state().following();
            let ready = match (&*ahead, &following) {
                (Some(ahead), Some(next)) => next.has_audio_of(&ahead.song),
                (ahead, next) => ahead.is_none() && next.is_none(),
            };
            if !ready {
                *ahead = following.as_ref().map(Loading::start);
            }
            let repeats = track.repeats_left();
            let blend = length.and_then(|length| {
                let over = self.state().blend(track, length, ahead.as_ref()?)?;
                Some((length, over))
            });
            tokio::select! {
                end = track.ended() => return Watched::Ended(end),
                () = async {
                    match blend {
                        Some((length, over)) => track.reaches(length - over).await,
                        None => std::future::pending().await,
                    }
                } => {
                    if let (Some((length, _)), Some(ahead)) = (blend, &*ahead)
                        && let Some((next, over)) = self.go_over(track, length, ahead)
                    {
                        return Watched::Blended(next, over);
                    }
                }
                () = track.repeats_change(repeats) => {}
                () = self.changed.notified() => {}
                () = async {
                    match ahead {
                        Some(ahead) => ahead.wait().await,
                        None => std::future::pending().await,
                    }
                } => {}
            }
        }
    }

    /// Waits for a song and makes it the current one.
    async fn next(&self) -> Song {
        loop {
            {
                let mut state = self.state();
                if !state.paused
                    && let Some(song) = state.advance()
                {
                    return song;
                }
            }
            self.changed.notified().await;
        }
    }

    fn is_wanted(&self) -> bool {
        let state = self.state();
        state
            .current
            .as_ref()
            .is_some_and(|now| now.fate == Fate::Play)
    }

    /// Waits for the audio of the current song; `None` when it is skipped
    /// meanwhile.
    async fn load(&self, mut loading: Loading) -> Option<Result<Input, InputError>> {
        loop {
            if let Some(result) = loading.result.take() {
                return Some(result);
            }
            tokio::select! {
                () = loading.wait() => {}
                () = self.changed.notified() => {
                    if !self.is_wanted() {
                        return None;
                    }
                }
            }
        }
    }

    /// Starts the loaded song; `None` when it was skipped meanwhile.
    fn start(
        &self,
        song: &Song,
        input: Input,
        fade_in: Duration,
    ) -> Option<(TrackHandle, Option<Duration>)> {
        let length = input.duration().or(song.duration());
        let mut state = self.state();
        let (volume, paused) = (state.volume, state.paused);
        #[cfg(feature = "mixer")]
        let equalizer = state.equalizer.clone();
        let current = state
            .current
            .as_mut()
            .filter(|now| now.fate == Fate::Play)?;
        let track = self.audio.start(
            input,
            &Start {
                only: false,
                volume,
                paused,
                fade_in,
                from: song.0.start,
                duration: length,
                #[cfg(feature = "mixer")]
                equalizer,
            },
        );
        current.track = Some(track.clone());
        let _ = self
            .events
            .send(CallEvent::SongStart { song: song.clone() });
        Some((track, length))
    }

    /// Fades the current song out and makes the next one the current one, if
    /// the time has come.
    fn go_over(
        &self,
        track: &TrackHandle,
        length: Duration,
        ahead: &Loading,
    ) -> Option<(Song, Duration)> {
        let mut state = self.state();
        let over = state.blend(track, length, ahead)?;
        // Positions are in whole frames.
        if track.position() + over + FRAME < length {
            // Moved back meanwhile.
            return None;
        }
        let song = state.current.as_ref()?.song.clone();
        // In one step with the check: nobody can take the next song out in
        // between.
        self.finish_in(&mut state, song, TrackEnd::Finished);
        let next = state.advance()?;
        track.fade_out(over);
        state.leaving = Some(track.clone());
        Some((next, over))
    }

    /// Decides what happens to the ended song.
    fn finish(&self, song: Song, end: TrackEnd) {
        self.finish_in(&mut self.state(), song, end);
    }

    fn finish_in(&self, state: &mut State, song: Song, end: TrackEnd) {
        let again = song.clone().rewound();
        let fate = state.current.take().map_or(Fate::Drop, |now| now.fate);
        match end {
            _ if fate == Fate::Drop => {}
            _ if fate == Fate::Wait => state.upcoming.push_front(song),
            TrackEnd::Finished if state.repeat == Repeat::Song => {
                state.upcoming.push_front(again);
            }
            // Whether the queue goes on after `Replaced` was decided when the
            // other track took over.
            TrackEnd::Finished | TrackEnd::Stopped | TrackEnd::Replaced => {
                if state.repeat == Repeat::Queue {
                    state.upcoming.push_back(again);
                }
            }
            TrackEnd::Failed(error) => {
                tracing::debug!(%error, "a song of the queue failed");
                let _ = self.events.send(CallEvent::SongFailed { song, error });
            }
        }
        if state.upcoming.is_empty() {
            let _ = self.events.send(CallEvent::QueueEnd);
        }
    }
}

/// Starts the queue of a call; its task ends with the call.
pub(crate) fn start(
    audio: Audio,
    events: broadcast::Sender<CallEvent>,
    mut call: watch::Receiver<CallState>,
    runtime: &Handle,
) -> Queue {
    let shared = Arc::new(Shared {
        audio,
        events,
        state: Mutex::new(State {
            upcoming: VecDeque::new(),
            current: None,
            repeat: Repeat::Off,
            paused: false,
            volume: 1.0,
            #[cfg(feature = "mixer")]
            equalizer: crate::Equalizer::new(),
            crossfade: Duration::ZERO,
            leaving: None,
            ended: false,
        }),
        changed: Notify::new(),
    });
    let task = Arc::clone(&shared);
    runtime.spawn(async move {
        tokio::select! {
            () = task.play() => {}
            _ = call.wait_for(|state| matches!(state, CallState::Disconnected(_))) => {}
        }
        let mut state = task.state();
        state.ended = true;
        state.current = None;
        state.upcoming.clear();
    });
    Queue { shared }
}

#[cfg(test)]
mod tests;
