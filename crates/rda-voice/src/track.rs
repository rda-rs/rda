//! Tracks: the inputs a call plays, and the handles that control them.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, mpsc, oneshot, watch};

use crate::input::{InputError, SeekError};
use crate::mixer::Command;
use crate::pacer::FRAME;

/// Identifies a track within its call, in the order tracks were started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackId(pub(crate) u64);

impl TrackId {
    /// The number of the track: 1 for the call's first track, counting up.
    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TrackId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "track {}", self.0)
    }
}

/// Why a track stopped playing.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackEnd {
    /// Its input had no more audio.
    Finished,
    /// [`TrackHandle::stop`] or [`Call::stop`](crate::Call::stop) was
    /// called, or the call ended.
    Stopped,
    /// [`Call::play_only`](crate::Call::play_only) started another track.
    Replaced,
    /// The input failed.
    Failed(InputError),
}

/// A track's state shared between its handles and the mixer, which reads
/// it every frame without locking.
#[derive(Debug)]
pub(crate) struct Shared {
    /// The volume as `f32` bits.
    volume: AtomicU32,
    paused: AtomicBool,
    stop: AtomicBool,
    /// Frames played, for the position.
    frames: AtomicU64,
    /// The number of frames at which `reached` is notified.
    cue: AtomicU64,
    reached: Notify,
    end: watch::Sender<Option<TrackEnd>>,
}

impl Shared {
    pub(crate) fn new() -> Self {
        Self {
            volume: AtomicU32::new(1.0f32.to_bits()),
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            cue: AtomicU64::new(u64::MAX),
            reached: Notify::new(),
            end: watch::Sender::new(None),
        }
    }

    /// Sets the volume and pause state a track starts with.
    pub(crate) fn begin(&self, volume: f32, paused: bool) {
        self.volume.store(gain(volume).to_bits(), Ordering::Relaxed);
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Changes the volume from `from` to `to`; `false` when it is not
    /// `from` any more because a handle set another one.
    pub(crate) fn move_volume(&self, from: f32, to: f32) -> bool {
        self.volume
            .compare_exchange(
                from.to_bits(),
                to.to_bits(),
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_ok()
    }

    /// Ends the track at its next frame.
    pub(crate) fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub(crate) fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub(crate) fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Counts one played frame.
    pub(crate) fn played(&self) {
        let frames = self.frames.fetch_add(1, Ordering::SeqCst) + 1;
        self.check_cue(frames);
    }

    fn check_cue(&self, frames: u64) {
        if frames >= self.cue.load(Ordering::SeqCst) {
            self.cue.store(u64::MAX, Ordering::SeqCst);
            self.reached.notify_one();
        }
    }

    /// Returns once the track has played up to `position`.
    async fn reaches(&self, position: Duration) {
        let cue = u64::try_from(position.as_nanos() / FRAME.as_nanos()).unwrap_or(u64::MAX);
        // One of the two sides sees what the other wrote last.
        self.cue.store(cue, Ordering::SeqCst);
        while self.frames.load(Ordering::SeqCst) < cue {
            self.reached.notified().await;
            self.cue.store(cue, Ordering::SeqCst);
        }
    }

    pub(crate) fn set_position(&self, position: Duration) {
        let frames = position.as_nanos() / FRAME.as_nanos();
        let frames = u64::try_from(frames).unwrap_or(u64::MAX);
        self.frames.store(frames, Ordering::SeqCst);
        self.check_cue(frames);
    }

    /// Records the end; the first end counts.
    pub(crate) fn finish(&self, reason: TrackEnd) {
        self.end.send_if_modified(|end| {
            if end.is_some() {
                return false;
            }
            *end = Some(reason);
            true
        });
    }
}

/// A volume that can be played: negative and non-finite ones are silent.
pub(crate) fn gain(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.max(0.0)
    } else {
        0.0
    }
}

/// Controls one playing track; cheap to clone.
///
/// Returned by [`Call::play`](crate::Call::play) and
/// [`Call::play_only`](crate::Call::play_only). Changes take effect at the
/// track's next 20 ms frame. Controlling a track that has ended does
/// nothing (seeking reports [`SeekError::Ended`]).
#[derive(Clone)]
pub struct TrackHandle {
    id: TrackId,
    shared: Arc<Shared>,
    mixer: mpsc::UnboundedSender<Command>,
}

impl fmt::Debug for TrackHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrackHandle")
            .field("id", &self.id)
            .field("paused", &self.is_paused())
            .field("volume", &self.volume())
            .field("end", &self.end())
            .finish()
    }
}

impl TrackHandle {
    pub(crate) fn new(
        id: TrackId,
        shared: Arc<Shared>,
        mixer: mpsc::UnboundedSender<Command>,
    ) -> Self {
        Self { id, shared, mixer }
    }

    /// The track's ID; [`CallEvent::TrackEnd`](crate::CallEvent::TrackEnd)
    /// carries it too.
    pub fn id(&self) -> TrackId {
        self.id
    }

    /// Pauses the track; the call's other tracks go on.
    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Relaxed);
        self.changed();
    }

    /// Resumes a paused track where it stopped.
    pub fn resume(&self) {
        self.shared.paused.store(false, Ordering::Relaxed);
        self.changed();
    }

    /// Whether the track is paused.
    pub fn is_paused(&self) -> bool {
        self.shared.is_paused()
    }

    /// Stops the track for good ([`TrackEnd::Stopped`]).
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.changed();
    }

    /// Sets the volume: 1.0 plays the input as it is (the default), 0.5
    /// at half the amplitude, 2.0 at double. Negative and non-finite
    /// values count as 0.0. The mix is clipped, so loud volumes distort.
    ///
    /// Without the `mixer` feature the volume has no effect: Opus input
    /// is sent as it is.
    pub fn set_volume(&self, volume: f32) {
        self.shared
            .volume
            .store(gain(volume).to_bits(), Ordering::Relaxed);
        self.changed();
    }

    /// Changes the volume to `volume` evenly over the time `over`, from
    /// what it is now. [`volume`](Self::volume) follows along.
    ///
    /// Another fade replaces a running one, and
    /// [`set_volume`](Self::set_volume) ends it. A fade advances with the
    /// audio: it waits while the track or the call is paused.
    ///
    /// Without the `mixer` feature the volume has no effect, so neither
    /// has a fade.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call, music: rda_voice::TrackHandle) -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use rda_voice::input::Input;
    ///
    /// // Lower the music while an announcement plays.
    /// music.fade_to(0.2, Duration::from_millis(500));
    /// call.play(Input::bytes(std::fs::read("news.opus")?)?).ended().await;
    /// music.fade_to(1.0, Duration::from_millis(500));
    /// # Ok(()) }
    /// ```
    pub fn fade_to(&self, volume: f32, over: Duration) {
        self.fade(volume, over, false);
    }

    /// Fades the track to silence over the time `over` and then stops it
    /// ([`TrackEnd::Stopped`]). A paused track stops at once.
    ///
    /// Without the `mixer` feature the track plays on unchanged for that
    /// time and then stops.
    pub fn fade_out(&self, over: Duration) {
        self.fade(0.0, over, true);
    }

    fn fade(&self, volume: f32, over: Duration, stop: bool) {
        let _ = self.mixer.send(Command::Fade {
            track: self.id,
            volume: gain(volume),
            over,
            stop,
        });
    }

    /// Changes how the track sounds, for example with more bass, until
    /// another equalizer is set. A flat one
    /// ([`Equalizer::new`](crate::Equalizer::new)) turns it off.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(music: rda_voice::TrackHandle) {
    /// use rda_voice::Equalizer;
    ///
    /// music.set_equalizer(&Equalizer::new().bass(8.0));
    /// # }
    /// ```
    #[cfg(feature = "mixer")]
    pub fn set_equalizer(&self, equalizer: &crate::Equalizer) {
        let _ = self.mixer.send(Command::Equalize {
            track: self.id,
            filters: equalizer.filters(),
        });
    }

    /// Returns once the track has played up to `position`; never when it
    /// ends before.
    pub(crate) async fn reaches(&self, position: Duration) {
        self.shared.reaches(position).await;
    }

    /// The volume set last.
    pub fn volume(&self) -> f32 {
        self.shared.volume()
    }

    /// How far the track has played (time spent paused does not count),
    /// in steps of 20 ms.
    pub fn position(&self) -> Duration {
        let frames = self.shared.frames.load(Ordering::Relaxed);
        FRAME.saturating_mul(u32::try_from(frames).unwrap_or(u32::MAX))
    }

    /// Moves the track to `position` from the start of its input.
    ///
    /// # Errors
    ///
    /// - [`SeekError::Unsupported`] when the input cannot seek; the track
    ///   plays on unchanged.
    /// - [`SeekError::Failed`] when the input failed while seeking.
    /// - [`SeekError::Ended`] when the track has ended (or the call has).
    pub async fn seek(&self, position: Duration) -> Result<(), SeekError> {
        let (reply, answer) = oneshot::channel();
        let command = Command::Seek {
            track: self.id,
            position,
            reply,
        };
        if self.mixer.send(command).is_err() {
            return Err(SeekError::Ended);
        }
        answer.await.unwrap_or(Err(SeekError::Ended))
    }

    /// Why the track ended, or `None` while it plays.
    pub fn end(&self) -> Option<TrackEnd> {
        self.shared.end.borrow().clone()
    }

    /// Waits until the track ends and returns why.
    pub async fn ended(&self) -> TrackEnd {
        let mut end = self.shared.end.subscribe();
        match end.wait_for(Option::is_some).await {
            Ok(end) => end.clone().unwrap_or(TrackEnd::Stopped),
            // The mixer is gone without recording an end.
            Err(_) => TrackEnd::Stopped,
        }
    }

    /// Tells the mixer to look at the track again (it may need to start
    /// sending).
    fn changed(&self) {
        let _ = self.mixer.send(Command::Changed);
    }
}
