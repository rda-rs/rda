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
//!     if let CallEvent::SongStart { song } = event {
//!         println!("now playing {}", song.title());
//!     }
//! }
//! # }
//! ```

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_model::id::UserId;
use tokio::runtime::Handle;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinSet;

use crate::call::{Audio, CallEvent, CallState, Start};
use crate::input::{Input, InputError};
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
    requested_by: Option<UserId>,
    duration: Option<Duration>,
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
            requested_by: None,
            duration: None,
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
            read(move || Ok(data.to_vec()))
        })
    }

    /// A song from the audio file at `path`, read shortly before it plays. See
    /// [`Input::bytes`] for the formats.
    ///
    /// Never make `path` from something a user typed: it can name any
    /// file the bot can read. Let users pick from a list instead.
    pub fn file(title: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self::new(title, move || {
            let path = path.clone();
            read(move || {
                std::fs::read(&path).map_err(|error| {
                    InputError::new(format!("cannot read {}: {error}", path.display()))
                })
            })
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

    /// Notes who asked for the song.
    #[must_use]
    pub fn requested_by(mut self, user: UserId) -> Self {
        self.inner().requested_by = Some(user);
        self
    }

    /// Notes how long the song plays, to show it. The queue does not use
    /// it.
    #[must_use]
    pub fn with_duration(mut self, duration: Duration) -> Self {
        self.inner().duration = Some(duration);
        self
    }

    fn inner(&mut self) -> &mut Inner {
        Arc::make_mut(&mut self.0)
    }

    /// The title.
    pub fn title(&self) -> &str {
        &self.0.title
    }

    /// Who asked for the song, if that was noted.
    pub fn requester(&self) -> Option<UserId> {
        self.0.requested_by
    }

    /// How long the song plays, if that was noted.
    pub fn duration(&self) -> Option<Duration> {
        self.0.duration
    }
}

/// Gets a file's bytes and opens them on a blocking thread.
async fn read(
    bytes: impl FnOnce() -> Result<Vec<u8>, InputError> + Send + 'static,
) -> Result<Input, InputError> {
    open(move || Input::bytes(bytes()?)).await
}

/// Opens an input on a blocking thread. A reader that panics on a broken
/// file is an error like any other.
pub(crate) async fn open(
    open: impl FnOnce() -> Result<Input, InputError> + Send + 'static,
) -> Result<Input, InputError> {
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
/// change of the order it may take a moment.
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
    /// 0 when it plays right away.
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
        if let Some(track) = state.track() {
            if paused {
                track.pause();
            } else {
                track.resume();
            }
        }
        drop(state);
        self.shared.changed.notify_one();
    }

    /// Whether the queue is paused.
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
    /// others wait.
    pub(crate) fn interrupt(&self) {
        let mut state = self.shared.state();
        if state.current.is_none() {
            return;
        }
        state.paused = true;
        if state.track().is_none() {
            state.end_current(Fate::Drop);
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

    fn end_current(&mut self, fate: Fate) -> Option<Song> {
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
        loop {
            let song = self.next().await;
            // Only of use if the order did not change meanwhile.
            let loading = ahead.take().filter(|ahead| ahead.song == song);
            let loading = loading.unwrap_or_else(|| Loading::start(&song));
            let end = match self.load(loading).await {
                Some(Ok(input)) => match self.start(&song, input) {
                    Some(track) => {
                        let end = self.watch(&track, &mut ahead).await;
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
    /// that comes after it into `ahead`.
    async fn watch(&self, track: &TrackHandle, ahead: &mut Option<Loading>) -> TrackEnd {
        loop {
            let following = self.state().following();
            if ahead.as_ref().map(|ahead| &ahead.song) != following.as_ref() {
                *ahead = following.as_ref().map(Loading::start);
            }
            tokio::select! {
                end = track.ended() => return end,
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
                    && let Some(song) = state.upcoming.pop_front()
                {
                    state.current = Some(Current {
                        song: song.clone(),
                        track: None,
                        fate: Fate::Play,
                    });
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
    fn start(&self, song: &Song, input: Input) -> Option<TrackHandle> {
        let mut state = self.state();
        let (volume, paused) = (state.volume, state.paused);
        let current = state
            .current
            .as_mut()
            .filter(|now| now.fate == Fate::Play)?;
        let track = self.audio.start(
            input,
            &Start {
                volume,
                paused,
                ..Start::default()
            },
        );
        current.track = Some(track.clone());
        let _ = self
            .events
            .send(CallEvent::SongStart { song: song.clone() });
        Some(track)
    }

    /// Decides what happens to the ended song.
    fn finish(&self, song: Song, end: TrackEnd) {
        let mut state = self.state();
        let dropped = state
            .current
            .take()
            .is_none_or(|now| now.fate == Fate::Drop);
        match end {
            _ if dropped => {}
            TrackEnd::Finished if state.repeat == Repeat::Song => {
                state.upcoming.push_front(song);
            }
            TrackEnd::Finished | TrackEnd::Stopped => {
                if state.repeat == Repeat::Queue {
                    state.upcoming.push_back(song);
                }
            }
            TrackEnd::Replaced => state.paused = true,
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
