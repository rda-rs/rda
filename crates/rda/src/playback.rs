//! Playback control shared by RDA's own voice client and the Lavalink
//! client (features `voice` or `lavalink`).
//!
//! [`PlaybackControl`] is the small set of commands both voice backends
//! understand: pause, resume, stop, seek, volume and a look at the current
//! state. Write a command once against the trait and it works whether the
//! bot plays audio itself (a voice
//! [`TrackHandle`](rda_voice::TrackHandle), feature `voice`) or on a
//! Lavalink server (a Lavalink [`Player`](rda_lavalink::Player), feature
//! `lavalink`).
//!
//! The trait covers playback control only. Starting tracks, queues,
//! filters, searching and node management differ too much between the two
//! backends to share one shape: use the backend's own types for them. A
//! call-wide seek is not offered either: a local call mixes several tracks,
//! each with its own position.
//!
//! # Examples
//!
//! A `/pause` command that toggles pause, written once for both backends:
//!
//! ```
//! use rda::playback::PlaybackControl;
//!
//! /// Pauses what plays, or resumes it when it is paused; returns the
//! /// answer for the user.
//! async fn toggle_pause<P: PlaybackControl>(player: &P) -> Result<&'static str, P::Error> {
//!     match player.state() {
//!         None => Ok("Nothing is playing."),
//!         Some(state) if state.paused => {
//!             player.resume().await?;
//!             Ok("Resumed.")
//!         }
//!         Some(_) => {
//!             player.pause().await?;
//!             Ok("Paused.")
//!         }
//!     }
//! }
//! ```
//!
//! A Lavalink bot calls it with the guild's player (`lavalink.player(guild)`),
//! a bot using RDA's own voice client with the `TrackHandle` it kept from
//! `call.play(..)`. Both error types convert into [`crate::Error`], so `?`
//! works in a handler.

use std::future::Future;
use std::time::Duration;

use rda_base::rt::{MaybeSend, MaybeSync};

/// The highest volume [`PlaybackControl::set_volume`] applies, in percent:
/// louder requests are lowered to it.
///
/// It is Lavalink's own maximum, applied to both backends so a command
/// behaves the same on either; locally, gains this high only distort.
// lavalink: Lavalink v4 REST API "Update Player": volume 0 to 1000, 100 is
// the default (as documented in twilight-lavalink's outgoing model).
pub const MAX_VOLUME: u16 = 1000;

/// What a track or player is doing, from [`PlaybackControl::state`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PlaybackState {
    /// Whether playback is paused.
    pub paused: bool,
    /// How far the track has played. A local track counts it in 20 ms
    /// frames (time spent paused does not count); Lavalink estimates it
    /// from the node's last report.
    pub position: Duration,
    /// The volume in percent: 100 is unchanged.
    pub volume: u16,
}

impl PlaybackState {
    /// A track that plays at `position` with the volume unchanged. For an
    /// implementation of [`PlaybackControl`] of your own; change the rest with
    /// [`paused`](Self::paused) and [`volume`](Self::volume), or in the
    /// fields.
    ///
    /// # Examples
    ///
    /// A player for tests that remembers what it was told:
    ///
    /// ```
    /// use std::convert::Infallible;
    /// use std::sync::Mutex;
    /// use std::time::Duration;
    ///
    /// use rda::playback::{PlaybackControl, PlaybackState};
    ///
    /// struct FakePlayer(Mutex<Option<PlaybackState>>);
    ///
    /// impl FakePlayer {
    ///     fn change(&self, change: impl FnOnce(&mut PlaybackState)) -> Result<(), Infallible> {
    ///         self.0.lock().unwrap().as_mut().map(change);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// impl PlaybackControl for FakePlayer {
    ///     type Error = Infallible;
    ///
    ///     async fn pause(&self) -> Result<(), Infallible> {
    ///         self.change(|state| state.paused = true)
    ///     }
    ///     async fn resume(&self) -> Result<(), Infallible> {
    ///         self.change(|state| state.paused = false)
    ///     }
    ///     async fn stop(&self) -> Result<(), Infallible> {
    ///         *self.0.lock().unwrap() = None;
    ///         Ok(())
    ///     }
    ///     async fn seek(&self, position: Duration) -> Result<(), Infallible> {
    ///         self.change(|state| state.position = position)
    ///     }
    ///     async fn set_volume(&self, percent: u16) -> Result<(), Infallible> {
    ///         self.change(|state| state.volume = percent)
    ///     }
    ///     fn state(&self) -> Option<PlaybackState> {
    ///         *self.0.lock().unwrap()
    ///     }
    /// }
    ///
    /// let playing = PlaybackState::new(Duration::from_secs(5)).volume(50);
    /// let player = FakePlayer(Mutex::new(Some(playing)));
    /// assert_eq!(player.state().unwrap().volume, 50);
    /// assert!(!player.state().unwrap().paused);
    /// ```
    #[must_use]
    pub const fn new(position: Duration) -> Self {
        Self {
            paused: false,
            position,
            volume: 100,
        }
    }

    /// Sets whether playback is paused.
    #[must_use]
    pub const fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    /// Sets the volume in percent.
    #[must_use]
    pub const fn volume(mut self, percent: u16) -> Self {
        self.volume = percent;
        self
    }
}

/// The playback commands RDA's two voice backends share.
///
/// Implemented for [`rda_voice::TrackHandle`] and [`rda_voice::Queue`], which
/// controls its current song (feature `voice`), and for
/// [`rda_lavalink::Player`] (feature `lavalink`); you can implement it for
/// your own handle too, for example a fake in tests (see
/// [`PlaybackState::new`]). Every command is
/// asynchronous because Lavalink sends a request to its node; the local
/// track handle finishes at once and the change takes effect at the
/// track's next 20 ms frame. The futures do nothing until awaited.
///
/// The backends differ in what one handle covers:
///
/// | | voice `TrackHandle` | Lavalink `Player` |
/// |---|---|---|
/// | controls | one track; the call's other tracks go on | the guild's player |
/// | [`stop`](Self::stop) | ends the track (`TrackEnd::Stopped`) | stops the track and empties the player's queue; the bot stays in the channel |
/// | [`seek`](Self::seek) on a source that cannot seek | `SeekError::Unsupported` | ignored by the node |
/// | [`set_volume`](Self::set_volume) | gain `percent / 100` on the mix (needs the `mixer` feature) | the player's volume |
/// | [`Error`](Self::Error) | [`rda_voice::input::SeekError`] (only `seek` fails) | [`rda_lavalink::Error`] |
///
/// The trait methods have the same names as the backends' inherent
/// methods, which Rust prefers in method calls on the concrete types; the
/// trait is meant for code generic over `P: PlaybackControl`.
///
/// # Examples
///
/// See the [module documentation](self).
pub trait PlaybackControl: MaybeSend + MaybeSync {
    /// The error a command can fail with. It converts into
    /// [`crate::Error`], so handlers can use `?`.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Pauses playback; pausing a paused track does nothing.
    ///
    /// # Errors
    ///
    /// Lavalink: the node request failed, or the player was destroyed.
    /// The local track handle never fails.
    fn pause(&self) -> impl Future<Output = Result<(), Self::Error>> + MaybeSend;

    /// Resumes paused playback where it stopped; resuming a playing track
    /// does nothing.
    ///
    /// # Errors
    ///
    /// As [`pause`](Self::pause).
    fn resume(&self) -> impl Future<Output = Result<(), Self::Error>> + MaybeSend;

    /// Stops playback for good (see the table above for what each backend
    /// stops).
    ///
    /// # Errors
    ///
    /// As [`pause`](Self::pause).
    fn stop(&self) -> impl Future<Output = Result<(), Self::Error>> + MaybeSend;

    /// Moves the current track to `position` from its start.
    ///
    /// # Errors
    ///
    /// Local track: the source cannot seek, failed while seeking, or the
    /// track has ended. Lavalink: as [`pause`](Self::pause).
    fn seek(&self, position: Duration)
    -> impl Future<Output = Result<(), Self::Error>> + MaybeSend;

    /// Sets the volume in percent: 100 plays the audio unchanged, 50 at
    /// half, 0 silent. Values above [`MAX_VOLUME`] (1000) are lowered to
    /// it; above 100 the sound may clip.
    ///
    /// # Errors
    ///
    /// As [`pause`](Self::pause).
    fn set_volume(&self, percent: u16)
    -> impl Future<Output = Result<(), Self::Error>> + MaybeSend;

    /// What plays right now, or `None` when nothing does: the local track
    /// has ended, or the Lavalink player has no track or was destroyed.
    /// Answers from local state, without a request.
    fn state(&self) -> Option<PlaybackState>;
}

/// The local mixer gain for a volume in percent.
#[cfg(feature = "voice")]
fn gain(percent: u16) -> f32 {
    f32::from(percent.min(MAX_VOLUME)) / 100.0
}

/// The volume in percent for a local mixer gain, rounded and saturating.
#[cfg(feature = "voice")]
fn percent(gain: f32) -> u16 {
    let percent = (gain * 100.0).round();
    if percent.is_nan() || percent <= 0.0 {
        0
    } else if percent >= f32::from(u16::MAX) {
        u16::MAX
    } else {
        // In range and whole after the checks above.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let percent = percent as u16;
        percent
    }
}

#[cfg(feature = "voice")]
impl PlaybackControl for rda_voice::TrackHandle {
    type Error = rda_voice::input::SeekError;

    async fn pause(&self) -> Result<(), Self::Error> {
        rda_voice::TrackHandle::pause(self);
        Ok(())
    }

    async fn resume(&self) -> Result<(), Self::Error> {
        rda_voice::TrackHandle::resume(self);
        Ok(())
    }

    async fn stop(&self) -> Result<(), Self::Error> {
        rda_voice::TrackHandle::stop(self);
        Ok(())
    }

    async fn seek(&self, position: Duration) -> Result<(), Self::Error> {
        rda_voice::TrackHandle::seek(self, position).await
    }

    async fn set_volume(&self, percent: u16) -> Result<(), Self::Error> {
        rda_voice::TrackHandle::set_volume(self, gain(percent));
        Ok(())
    }

    fn state(&self) -> Option<PlaybackState> {
        if self.end().is_some() {
            return None;
        }
        Some(PlaybackState {
            paused: self.is_paused(),
            position: self.position(),
            volume: percent(self.volume()),
        })
    }
}

/// Controls the queue's current song. `stop` empties the queue, and the
/// volume holds for the next songs too.
#[cfg(feature = "voice")]
impl PlaybackControl for rda_voice::Queue {
    type Error = rda_voice::input::SeekError;

    async fn pause(&self) -> Result<(), Self::Error> {
        rda_voice::Queue::pause(self);
        Ok(())
    }

    async fn resume(&self) -> Result<(), Self::Error> {
        rda_voice::Queue::resume(self);
        Ok(())
    }

    async fn stop(&self) -> Result<(), Self::Error> {
        rda_voice::Queue::stop(self);
        Ok(())
    }

    async fn seek(&self, position: Duration) -> Result<(), Self::Error> {
        match self.track() {
            Some(track) => track.seek(position).await,
            None => Err(rda_voice::input::SeekError::Ended),
        }
    }

    async fn set_volume(&self, percent: u16) -> Result<(), Self::Error> {
        rda_voice::Queue::set_volume(self, gain(percent));
        Ok(())
    }

    fn state(&self) -> Option<PlaybackState> {
        PlaybackControl::state(&self.track()?)
    }
}

#[cfg(feature = "lavalink")]
impl PlaybackControl for rda_lavalink::Player {
    type Error = rda_lavalink::Error;

    async fn pause(&self) -> Result<(), Self::Error> {
        rda_lavalink::Player::pause(self, true).await.map(drop)
    }

    async fn resume(&self) -> Result<(), Self::Error> {
        rda_lavalink::Player::pause(self, false).await.map(drop)
    }

    async fn stop(&self) -> Result<(), Self::Error> {
        rda_lavalink::Player::stop(self).await.map(drop)
    }

    async fn seek(&self, position: Duration) -> Result<(), Self::Error> {
        rda_lavalink::Player::seek(self, position).await.map(drop)
    }

    async fn set_volume(&self, percent: u16) -> Result<(), Self::Error> {
        // The player clamps to the same maximum.
        rda_lavalink::Player::set_volume(self, percent)
            .await
            .map(drop)
    }

    fn state(&self) -> Option<PlaybackState> {
        let snapshot = self.snapshot()?;
        snapshot.track.as_ref()?;
        Some(PlaybackState {
            paused: snapshot.paused,
            position: snapshot.position,
            volume: snapshot.volume,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[cfg(feature = "voice")]
    #[test]
    fn local_volumes_map_to_gains_and_back() {
        assert!((gain(100) - 1.0).abs() < f32::EPSILON);
        assert!((gain(50) - 0.5).abs() < f32::EPSILON);
        assert!(gain(0).abs() < f32::EPSILON);
        // Clamped to the shared maximum.
        assert!((gain(u16::MAX) - 10.0).abs() < f32::EPSILON);
        assert_eq!(percent(1.0), 100);
        assert_eq!(percent(0.333), 33);
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(-1.0), 0);
        assert_eq!(percent(f32::NAN), 0);
        assert_eq!(percent(f32::INFINITY), u16::MAX);
        for volume in [0, 1, 37, 100, 250, MAX_VOLUME] {
            assert_eq!(percent(gain(volume)), volume);
        }
    }

    /// Both backends' handles implement the trait with errors that
    /// convert into the framework's error.
    #[test]
    fn backends_implement_the_trait() {
        fn assert_control<P: PlaybackControl>()
        where
            crate::Error: From<P::Error>,
        {
        }
        #[cfg(feature = "voice")]
        assert_control::<rda_voice::TrackHandle>();
        #[cfg(feature = "lavalink")]
        assert_control::<rda_lavalink::Player>();
        // The shared maximum is Lavalink's.
        #[cfg(feature = "lavalink")]
        assert_eq!(MAX_VOLUME, rda_lavalink::player::MAX_VOLUME);
    }

    /// A fake backend: what a test double of a bot's own looks like.
    #[derive(Default)]
    struct Fake {
        state: Mutex<Option<PlaybackState>>,
    }

    #[derive(Debug)]
    struct Nothing;

    impl std::fmt::Display for Nothing {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("nothing is playing")
        }
    }

    impl std::error::Error for Nothing {}

    impl Fake {
        fn change(&self, change: impl FnOnce(&mut PlaybackState)) -> Result<(), Nothing> {
            let mut state = self.state.lock().unwrap();
            change(state.as_mut().ok_or(Nothing)?);
            Ok(())
        }
    }

    impl PlaybackControl for Fake {
        type Error = Nothing;

        async fn pause(&self) -> Result<(), Nothing> {
            self.change(|state| state.paused = true)
        }

        async fn resume(&self) -> Result<(), Nothing> {
            self.change(|state| state.paused = false)
        }

        async fn stop(&self) -> Result<(), Nothing> {
            self.state.lock().unwrap().take().ok_or(Nothing)?;
            Ok(())
        }

        async fn seek(&self, position: Duration) -> Result<(), Nothing> {
            self.change(|state| state.position = position)
        }

        async fn set_volume(&self, percent: u16) -> Result<(), Nothing> {
            self.change(|state| state.volume = percent.min(MAX_VOLUME))
        }

        fn state(&self) -> Option<PlaybackState> {
            *self.state.lock().unwrap()
        }
    }

    async fn toggle_pause<P: PlaybackControl>(player: &P) -> Result<&'static str, P::Error> {
        match player.state() {
            None => Ok("Nothing is playing."),
            Some(state) if state.paused => {
                player.resume().await?;
                Ok("Resumed.")
            }
            Some(_) => {
                player.pause().await?;
                Ok("Paused.")
            }
        }
    }

    #[tokio::test]
    async fn generic_commands_drive_any_backend() {
        let fake = Fake::default();
        assert_eq!(toggle_pause(&fake).await.unwrap(), "Nothing is playing.");
        *fake.state.lock().unwrap() = Some(PlaybackState {
            paused: false,
            position: Duration::ZERO,
            volume: 100,
        });
        assert_eq!(toggle_pause(&fake).await.unwrap(), "Paused.");
        assert_eq!(toggle_pause(&fake).await.unwrap(), "Resumed.");
        fake.seek(Duration::from_secs(30)).await.unwrap();
        fake.set_volume(5000).await.unwrap();
        let state = fake.state().unwrap();
        assert_eq!(state.position, Duration::from_secs(30));
        assert_eq!(state.volume, MAX_VOLUME);
        fake.stop().await.unwrap();
        assert_eq!(fake.state(), None);
        let error: crate::Error = fake.pause().await.unwrap_err().into();
        assert!(error.to_string().contains("nothing is playing"), "{error}");
    }
}
