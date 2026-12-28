//! A call: one guild's voice connection and the audio it plays.
//!
//! Each call has a driver task. It collects the bot's voice session ID and
//! the voice server (token and endpoint), connects once it has both, and
//! follows moves and server changes with a fresh session. The audio runs
//! on the call's mixer thread ([`player`](crate::player)), which the
//! driver hands each established session. [`Call`] is the handle to both.

use std::collections::HashSet;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_model::gateway::voice::{VoiceShardSender, VoiceStateRequest};
use rda_model::id::{ChannelId, GuildId, UserId};
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

#[cfg(feature = "dave")]
use crate::dave::{self, Dave};
use crate::error::DisconnectReason;
#[cfg(feature = "dave")]
use crate::error::VerificationError;
use crate::gateway::close::CloseAction;
use crate::gateway::connection::{self, Command, Connection, Event, MemberEvent, Target};
use crate::gateway::payload::{Credentials, SPEAKING_MICROPHONE, SPEAKING_PRIORITY};
use crate::input::{Input, InputError};
use crate::metrics::Metrics;
use crate::mixer::{self, Track};
use crate::player::{self, Counters};
use crate::pool::MixerPool;
use crate::queue::{self, Queue, Song};
#[cfg(feature = "receive")]
use crate::receive::{self, task::ReceiveTask};
use crate::track::{Shared, TrackEnd, TrackHandle, TrackId};
use crate::udp::Keepalive;

/// Where a call stands.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallState {
    /// Joining: waiting for Discord's answer or setting up the session.
    Connecting,
    /// Connected: audio is sent.
    Connected,
    /// The connection dropped, or the bot moved: a new connection is
    /// being set up. Audio pauses meanwhile.
    Reconnecting,
    /// The call ended for good.
    Disconnected(DisconnectReason),
}

/// Something that happened in a call; see [`Call::events`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallEvent {
    /// The voice connection is ready (also after a reconnect).
    Connected,
    /// The connection dropped or the bot moved; a new connection is being
    /// set up.
    Reconnecting,
    /// The call ended for good. The last event: the tracks that still played
    /// have ended before it.
    Disconnected(DisconnectReason),
    /// A track ended.
    #[non_exhaustive]
    TrackEnd {
        /// The track, as [`TrackHandle::id`] tells it.
        track: TrackId,
        /// Why it ended.
        reason: TrackEnd,
    },
    /// A member started sending audio (only when the voice manager
    /// receives audio, see `VoiceBuilder::receive`).
    #[non_exhaustive]
    SpeakingStart {
        /// The member.
        user: UserId,
    },
    /// A member stopped sending audio for a moment (only when receiving).
    #[non_exhaustive]
    SpeakingEnd {
        /// The member.
        user: UserId,
    },
    /// A member left the voice channel (only when receiving).
    #[non_exhaustive]
    ClientDisconnect {
        /// The member.
        user: UserId,
    },
    /// A song of the call's [`Queue`] started playing.
    #[non_exhaustive]
    SongStart {
        /// The song.
        song: Song,
    },
    /// A song of the call's [`Queue`] could not be loaded or failed while
    /// it played; the queue goes on with the next one.
    #[non_exhaustive]
    SongFailed {
        /// The song.
        song: Song,
        /// What went wrong.
        error: InputError,
    },
    /// The last song of the call's [`Queue`] ended and none is waiting.
    QueueEnd,
}

/// Counters of a call's outgoing audio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CallStats {
    /// Audio and silence packets sent.
    pub frames_sent: u64,
    /// Frames dropped because the sender was more than 40 ms late.
    pub frames_late: u64,
    /// Packets the UDP socket did not take (its buffer was full, or the
    /// network failed), and frames of an end-to-end encrypted call that
    /// could not be encrypted (no key yet, for example while the voice
    /// server re-adds the bot to the group). Such frames are never sent
    /// unencrypted.
    pub frames_dropped: u64,
    /// Frames in which a track was silent because its audio was not
    /// decoded in time: the machine is too busy. The moment a track needs
    /// at its start and after seeking does not count. Only sources that
    /// decode while they play have such frames, see
    /// `input::Decoded`.
    pub frames_underrun: u64,
}

/// The DAVE state of a call's current voice session, if it has one.
#[cfg(feature = "dave")]
type DaveSlot = Arc<std::sync::Mutex<Option<Arc<std::sync::Mutex<Dave>>>>>;

/// Locks a mutex, ignoring poisoning (the guarded state stays usable).
#[cfg(feature = "dave")]
fn lock<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Wakes a driver when the audio it should receive may have changed.
#[derive(Debug, Default)]
struct SinkWatch {
    #[cfg(feature = "receive")]
    receive: Option<Arc<receive::Shared>>,
}

impl SinkWatch {
    /// Waits for a change; never without receiving.
    async fn changed(&self) {
        #[cfg(feature = "receive")]
        if let Some(receive) = &self.receive {
            return receive.wants_changed().await;
        }
        std::future::pending().await
    }
}

/// What the manager and the [`Call`] handle tell a driver.
pub(crate) enum Control {
    /// Someone wants the bot in `channel`; answers once the state shows it.
    /// `number` tells the join apart from the call's other ones.
    Join {
        channel: ChannelId,
        number: u64,
        ack: oneshot::Sender<Joining>,
    },
    /// The join with this number got no connection in time, could not be
    /// sent, or nobody waits for it any more; answers once it is undone.
    JoinFailed {
        number: u64,
        done: oneshot::Sender<()>,
    },
    VoiceState {
        channel: Option<ChannelId>,
        session_id: String,
    },
    Server {
        token: String,
        endpoint: Option<String>,
    },
    /// The shard started a new session: voice connections are gone.
    Rejoin,
    /// The shard resumed its session: voice connections are still valid,
    /// but a voice state sent right before the outage may be lost.
    ShardResumed,
    /// The shard has no session, so that Discord cannot answer.
    ShardOffline,
    ShardClosed,
    /// The call's own mute or deafen flag changed.
    OwnFlags,
    /// The call became a priority speaker, or stopped being one.
    Priority,
    Leave,
}

/// What a join has to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Joining {
    /// Nothing: the call is connected in the channel.
    There,
    /// Wait: a voice state for the channel is on its way.
    Wait,
    /// Send the voice state, and wait.
    Send,
}

/// What a call goes back to when a move gets no answer.
struct Before {
    channel: Option<ChannelId>,
    session_id: Option<String>,
    server: Option<(String, String)>,
}

/// What the handles and the driver of a call both know about the bot in
/// its channel.
#[derive(Debug, Default)]
pub(crate) struct Own {
    mute: AtomicBool,
    deaf: AtomicBool,
    /// Whether the bot speaks with priority.
    priority: AtomicBool,
    /// The channel the bot is in; 0 for none.
    channel: AtomicU64,
    /// The latest round trip to the voice gateway in nanoseconds; 0 while
    /// it was not measured.
    latency: AtomicU64,
    /// Whether the voice server was asked over UDP and has not answered.
    awaiting_udp: AtomicBool,
    /// Whether the whole call is paused. Held while the mixer is told, so
    /// that two handles cannot leave it in the other state.
    paused: Mutex<bool>,
    /// Whether a join has returned the call.
    joined: AtomicBool,
}

impl Own {
    /// Whether the bot is muted and deafened by its own choice.
    pub(crate) fn flags(&self) -> (bool, bool) {
        (
            self.mute.load(Ordering::Relaxed),
            self.deaf.load(Ordering::Relaxed),
        )
    }

    /// Whether Discord gave the call a voice server that has not answered
    /// over UDP so far.
    pub(crate) fn awaits_udp(&self) -> bool {
        self.awaiting_udp.load(Ordering::Relaxed)
    }

    /// Whether no join returned the call before; asked once by each join that
    /// does.
    pub(crate) fn is_first_join(&self) -> bool {
        !self.joined.swap(true, Ordering::Relaxed)
    }
}

/// Where a driver gets the current voice state sender.
pub(crate) type SenderSource = Arc<dyn Fn() -> Option<Arc<dyn VoiceShardSender>> + Send + Sync>;

/// What a driver needs.
pub(crate) struct Settings {
    pub(crate) guild: GuildId,
    pub(crate) user: UserId,
    pub(crate) clock: Arc<dyn Clock>,
    /// Where the mixer thread runs `clock`'s timers: `None` for a runtime
    /// of its own (the real clock).
    pub(crate) runtime: Option<Handle>,
    /// How long a join waits for its answer.
    pub(crate) join_timeout: Duration,
    /// How long to wait for a voice server after a disconnect.
    pub(crate) reconnect_timeout: Duration,
    /// How long the bot stays alone in the channel.
    pub(crate) leave_when_empty: Option<Duration>,
    /// Connect with `ws://` (tests).
    pub(crate) plain: bool,
    /// Plays in a test instead of connecting to a voice server.
    #[cfg(feature = "test-util")]
    pub(crate) fake: Option<Arc<crate::testing::Players>>,
    /// The manager's metrics sink.
    pub(crate) metrics: Arc<Metrics>,
    /// The manager's mixer threads.
    pub(crate) mixers: Arc<MixerPool>,
    pub(crate) sender: SenderSource,
    /// Called once when the driver stops.
    pub(crate) on_end: Box<dyn FnOnce() + Send>,
    /// Receive the other members' audio (and join undeafened).
    #[cfg(feature = "receive")]
    pub(crate) receive: bool,
}

/// One guild's voice connection; cheap to clone.
///
/// Get one from [`Voice::join`](crate::Voice::join) or
/// [`Voice::call`](crate::Voice::call). A call plays any number of tracks
/// at once, mixed together; [`play`](Self::play) starts one and returns
/// its [`TrackHandle`]. Commands do nothing once the call has ended.
#[derive(Clone, Debug)]
pub struct Call {
    guild: GuildId,
    control: mpsc::UnboundedSender<Control>,
    audio: Audio,
    /// Made when it is first used.
    queue: Arc<OnceLock<Queue>>,
    /// Where the queue's task runs.
    runtime: Handle,
    state: watch::Receiver<CallState>,
    events: broadcast::Sender<CallEvent>,
    counters: Arc<Counters>,
    own: Arc<Own>,
    #[cfg(feature = "receive")]
    receive: Option<Arc<receive::Shared>>,
    #[cfg(feature = "dave")]
    dave: DaveSlot,
}

/// Starts tracks in a call.
#[derive(Clone, Debug)]
pub(crate) struct Audio {
    mixer: mpsc::UnboundedSender<mixer::Command>,
    /// The number of the last track started.
    tracks: Arc<AtomicU64>,
}

/// How a track starts.
pub(crate) struct Start {
    /// End the call's other tracks.
    pub(crate) only: bool,
    pub(crate) volume: f32,
    pub(crate) paused: bool,
    /// Rise from silence to `volume` over this time.
    pub(crate) fade_in: Duration,
    /// Where in the input it starts.
    pub(crate) from: Duration,
    /// How long the input plays, should it not know.
    pub(crate) duration: Option<Duration>,
    #[cfg(feature = "mixer")]
    pub(crate) equalizer: crate::Equalizer,
}

impl Default for Start {
    fn default() -> Self {
        Self {
            only: false,
            volume: 1.0,
            paused: false,
            fade_in: Duration::ZERO,
            from: Duration::ZERO,
            duration: None,
            #[cfg(feature = "mixer")]
            equalizer: crate::Equalizer::new(),
        }
    }
}

impl Audio {
    pub(crate) fn start(&self, input: Input, start: &Start) -> TrackHandle {
        let id = TrackId(self.tracks.fetch_add(1, Ordering::Relaxed) + 1);
        let shared = Arc::new(Shared::new());
        let duration = input.duration().or(start.duration);
        let mut track = Track::new(id, Arc::clone(&shared), input);
        track.start_at = start.from;
        #[cfg(feature = "test-util")]
        {
            track.length = duration;
        }
        #[cfg(feature = "mixer")]
        {
            track.filters = start.equalizer.filters();
        }
        if start.fade_in.is_zero() {
            shared.begin(start.volume, start.paused);
        } else {
            shared.begin(0.0, start.paused);
            track.fade_to(start.volume, start.fade_in, false);
        }
        let handle = TrackHandle::new(id, shared, self.mixer.clone()).with_duration(duration);
        let only = start.only;
        if let Err(error) = self.mixer.send(mixer::Command::Play { track, only }) {
            // The call has ended: the track ends at once.
            drop(error);
        }
        handle
    }
}

impl Call {
    /// The guild of the call.
    pub fn guild_id(&self) -> GuildId {
        self.guild
    }

    /// The call's current state.
    pub fn state(&self) -> CallState {
        self.state.borrow().clone()
    }

    /// The voice channel the bot is in, also after someone moved it;
    /// `None` until Discord answered the join, and once the call has ended.
    pub fn channel_id(&self) -> Option<ChannelId> {
        ChannelId::new(self.own.channel.load(Ordering::Relaxed))
    }

    /// How long the voice gateway took to answer the last heartbeat: a
    /// measure of the connection to the voice server. `None` until the
    /// first answer of a connection, which takes some seconds.
    pub fn latency(&self) -> Option<Duration> {
        match self.own.latency.load(Ordering::Relaxed) {
            0 => None,
            nanos => Some(Duration::from_nanos(nanos)),
        }
    }

    /// Shows the bot as muted by itself, or no longer. A call starts
    /// unmuted.
    ///
    /// It is the icon the members see. The tracks go on, so
    /// [`pause`](Self::pause) them as well when the bot should fall silent.
    ///
    /// The setting stays for the life of the call, across moves and
    /// reconnects. Nothing happens once the call has ended.
    pub fn set_self_mute(&self, mute: bool) {
        if self.own.mute.swap(mute, Ordering::Relaxed) != mute {
            self.send(Control::OwnFlags);
        }
    }

    /// Shows the bot as deafened by itself, or no longer. A call starts
    /// deafened, which tells the members that nobody listens to them; it
    /// starts undeafened when the voice manager receives audio
    /// (`VoiceBuilder::receive`).
    ///
    /// Discord sends a deafened bot no audio, so deafening it also stops
    /// receiving. Undeafening does not turn receiving on.
    ///
    /// The setting stays for the life of the call, across moves and
    /// reconnects. Nothing happens once the call has ended.
    pub fn set_self_deaf(&self, deaf: bool) {
        if self.own.deaf.swap(deaf, Ordering::Relaxed) != deaf {
            self.send(Control::OwnFlags);
        }
    }

    /// Whether the bot is muted by its own choice
    /// ([`set_self_mute`](Self::set_self_mute)). A moderator's mute is not
    /// included; the bot's voice state has it.
    pub fn is_self_muted(&self) -> bool {
        self.own.flags().0
    }

    /// Whether the bot is deafened by its own choice; see
    /// [`set_self_deaf`](Self::set_self_deaf).
    pub fn is_self_deafened(&self) -> bool {
        self.own.flags().1
    }

    /// Makes the bot a priority speaker, or no longer: while it plays, the
    /// clients of the members turn everyone else down, as for an announcement
    /// over a conversation. The bot needs the Priority Speaker permission in
    /// the channel.
    ///
    /// It can change while a track plays. The setting stays for the life of
    /// the call, across moves and reconnects. Nothing happens once the call
    /// has ended.
    pub fn set_priority(&self, priority: bool) {
        if self.own.priority.swap(priority, Ordering::Relaxed) != priority {
            self.send(Control::Priority);
        }
    }

    /// Whether the bot speaks with priority; see
    /// [`set_priority`](Self::set_priority).
    pub fn is_priority(&self) -> bool {
        self.own.priority.load(Ordering::Relaxed)
    }

    /// What the driver of the call shares with its handles.
    pub(crate) fn own(&self) -> &Own {
        &self.own
    }

    /// The counters of the call's outgoing audio.
    pub fn stats(&self) -> CallStats {
        CallStats {
            frames_sent: self.counters.sent.load(Ordering::Relaxed),
            frames_late: self.counters.late.load(Ordering::Relaxed),
            frames_dropped: self.counters.dropped.load(Ordering::Relaxed),
            frames_underrun: self.counters.underrun.load(Ordering::Relaxed),
        }
    }

    /// The call's events from now on. Each call of this method makes its
    /// own receiver. For a call that has ended there are none.
    pub fn events(&self) -> CallEvents {
        CallEvents {
            receiver: self.events.subscribe(),
            // Read after subscribing: the state changes before the last
            // event goes out.
            ended: matches!(&*self.state.borrow(), CallState::Disconnected(_)),
        }
    }

    /// Starts a track playing `input`, mixed with the tracks already
    /// playing, and returns its handle. While the call is reconnecting,
    /// tracks wait.
    ///
    /// A single Opus track at volume 1.0 is sent as it is; with several
    /// tracks, PCM input or another volume, the call decodes, mixes and
    /// encodes (feature `mixer`, on by default). Without the feature only
    /// the newest playing track is heard.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_voice::input::Input;
    ///
    /// let music = call.play(Input::bytes(std::fs::read("music.opus")?)?);
    /// music.set_volume(0.3);
    /// let chime = call.play(Input::bytes(std::fs::read("chime.wav")?)?);
    /// chime.ended().await;
    /// music.set_volume(1.0);
    /// # Ok(()) }
    /// ```
    pub fn play(&self, input: impl Into<Input>) -> TrackHandle {
        self.audio.start(input.into(), &Start::default())
    }

    /// A track playing `input` that is not started yet, to choose its volume,
    /// where it starts and whether it is paused first. Nothing plays until
    /// [`PreparedTrack::play`] or [`PreparedTrack::play_only`].
    ///
    /// The same can be changed through the [`TrackHandle`] of a track that
    /// plays, but its first moments may then already be heard as they were.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(call: rda_voice::Call) -> Result<(), Box<dyn std::error::Error>> {
    /// use std::time::Duration;
    /// use rda_voice::input::Input;
    ///
    /// // Goes on in the second minute, not too loud.
    /// let input = Input::bytes(std::fs::read("audiobook.mp3")?)?;
    /// let track = call
    ///     .prepare(input)
    ///     .volume(0.5)
    ///     .start_at(Duration::from_secs(60))
    ///     .play();
    /// # let _ = track;
    /// # Ok(()) }
    /// ```
    pub fn prepare(&self, input: impl Into<Input>) -> PreparedTrack<'_> {
        PreparedTrack {
            call: self,
            input: input.into(),
            start: Start::default(),
        }
    }

    /// Like [`play`](Self::play), but the track starts silent and reaches
    /// its full volume after the time `over`. See
    /// [`TrackHandle::fade_out`] for the other end. Without the `mixer`
    /// feature it is heard in full from the start.
    pub fn fade_in(&self, input: impl Into<Input>, over: Duration) -> TrackHandle {
        let start = Start {
            fade_in: over,
            ..Start::default()
        };
        self.audio.start(input.into(), &start)
    }

    /// Starts a track playing `input` and ends every other track
    /// ([`TrackEnd::Replaced`]). Resumes a paused call.
    ///
    /// The songs that wait in the [`queue`](Self::queue) go on waiting until
    /// [`Queue::resume`]. The song that played counts as skipped, so it is
    /// gone unless the queue repeats
    /// ([`Repeat::Queue`](crate::queue::Repeat::Queue)). When no song is left
    /// the queue is not paused: one pushed later starts right away, mixed with
    /// `input` if that still plays.
    pub fn play_only(&self, input: impl Into<Input>) -> TrackHandle {
        self.prepare(input).play_only()
    }

    /// The call's queue: songs that play one after the other. Every call
    /// of this method returns the same queue; it is empty at first and
    /// ends with the call.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(call: rda_voice::Call) {
    /// use rda_voice::queue::Song;
    ///
    /// let queue = call.queue();
    /// queue.push(Song::file("Intro", "intro.opus"));
    /// let ahead = queue.push(Song::file("Ode to Joy", "ode.mp3"));
    /// println!("{ahead} songs come first");
    /// # }
    /// ```
    pub fn queue(&self) -> Queue {
        self.queue
            .get_or_init(|| {
                queue::start(
                    self.audio.clone(),
                    self.events.clone(),
                    self.state.clone(),
                    &self.runtime,
                )
            })
            .clone()
    }

    /// Stops every track ([`TrackEnd::Stopped`]) and empties the
    /// [`queue`](Self::queue); five frames of silence end the audio
    /// cleanly. A paused call is no longer paused, so what comes next is
    /// heard.
    pub fn stop(&self) {
        if let Some(queue) = self.queue.get() {
            queue.stop();
        }
        let _ = self.audio.mixer.send(mixer::Command::StopAll);
        // After the tracks have ended, so that none of them goes on for a
        // moment.
        self.set_paused(false);
    }

    /// Encodes the call's audio with `bits` per second from the next frame
    /// on. Default 128 000, which is transparent for most music.
    ///
    /// Lower it (say, to 64 000) to save bandwidth or for speech, raise it for
    /// music in a channel whose own bitrate is higher. Values outside
    /// Opus' range of 6 000 to 510 000 are moved into it. The setting stays
    /// for the life of the call.
    ///
    /// It concerns what the call encodes: a single Opus track at volume 1.0
    /// is sent as it is, with the bitrate of its file.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(call: rda_voice::Call, channel_bitrate: Option<u32>) {
    /// // As good as the voice channel is set to.
    /// call.set_bitrate(channel_bitrate.unwrap_or(64_000));
    /// # }
    /// ```
    #[cfg(feature = "mixer")]
    pub fn set_bitrate(&self, bits: u32) {
        let _ = self.audio.mixer.send(mixer::Command::Bitrate(bits));
    }

    /// Pauses the whole call: no track advances until
    /// [`resume`](Self::resume), also none that starts meanwhile.
    /// [`stop`](Self::stop) and [`play_only`](Self::play_only) end the pause
    /// too. Tracks paused on their own stay paused after it.
    pub fn pause(&self) {
        self.set_paused(true);
    }

    /// Resumes a paused call.
    pub fn resume(&self) {
        self.set_paused(false);
    }

    /// Whether the whole call is paused by [`pause`](Self::pause). A track or
    /// a [`queue`](Self::queue) paused on its own does not count; ask it
    /// ([`TrackHandle::is_paused`], [`Queue::is_paused`]).
    ///
    /// # Examples
    ///
    /// One button for both:
    ///
    /// ```no_run
    /// # fn example(call: rda_voice::Call) {
    /// if call.is_paused() {
    ///     call.resume();
    /// } else {
    ///     call.pause();
    /// }
    /// # }
    /// ```
    pub fn is_paused(&self) -> bool {
        *self.paused()
    }

    fn paused(&self) -> MutexGuard<'_, bool> {
        let paused = self.own.paused.lock();
        paused.unwrap_or_else(PoisonError::into_inner)
    }

    fn set_paused(&self, paused: bool) {
        let mut now = self.paused();
        *now = paused;
        let _ = self.audio.mixer.send(mixer::Command::Pause(paused));
    }

    /// Leaves the voice channel and ends the call
    /// ([`DisconnectReason::Left`]). Returns once the call has ended.
    pub async fn leave(&self) {
        let _ = self.control.send(Control::Leave);
        let mut state = self.state.clone();
        let _ = state
            .wait_for(|state| matches!(state, CallState::Disconnected(_)))
            .await;
    }

    /// The voice privacy code of the call: 30 digits derived from the
    /// call's current encryption group, the same for every member of an
    /// end-to-end encrypted call. Members compare it with the code their
    /// client shows: when the codes match, everyone shares the same
    /// encryption keys and nobody else, Discord included, can listen in.
    ///
    /// The code changes whenever someone joins or leaves (each new MLS
    /// epoch). `None` while the call is not end-to-end encrypted: it is
    /// connecting, the bot is alone or being added to the group, or the
    /// call uses no DAVE.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(call: rda_voice::Call) {
    /// match call.voice_privacy_code() {
    ///     Some(code) => println!("privacy code: {code}"),
    ///     None => println!("the call is not end-to-end encrypted right now"),
    /// }
    /// # }
    /// ```
    #[cfg(feature = "dave")]
    pub fn voice_privacy_code(&self) -> Option<String> {
        let dave = lock(&self.dave).clone()?;
        lock(&dave).privacy_code()
    }

    /// The verification code of the bot and `user`: 45 digits derived
    /// from both members' identity keys. The member compares it with the
    /// code their client shows when they verify the bot: matching codes
    /// prove that the member talks to this bot, with no one in between.
    ///
    /// The bot makes a new identity key each time it joins a call's
    /// encryption group (also after a reconnect), so the code changes
    /// then. Computing it takes tens of milliseconds of CPU
    /// and about 16 MiB of memory (scrypt); it runs on a blocking thread.
    ///
    /// # Errors
    ///
    /// - [`VerificationError::NotConnected`] while the call has no voice
    ///   session.
    /// - [`VerificationError::NotEncrypted`] while the call is not end-to-end
    ///   encrypted.
    /// - [`VerificationError::NotInGroup`] when `user` is not a member of
    ///   the call's encryption group.
    /// - [`VerificationError::Failed`] when the computation fails.
    #[cfg(feature = "dave")]
    pub async fn verification_code(&self, user: UserId) -> Result<String, VerificationError> {
        let dave = lock(&self.dave)
            .clone()
            .ok_or(VerificationError::NotConnected)?;
        let fingerprints = lock(&dave).fingerprints(user.get())?;
        tokio::task::spawn_blocking(move || dave::verification_code(fingerprints))
            .await
            .map_err(|error| VerificationError::Failed(error.to_string()))?
    }

    /// The receive state, when the call receives audio.
    #[cfg(feature = "receive")]
    pub(crate) fn receive_shared(&self) -> Option<Arc<receive::Shared>> {
        self.receive.clone()
    }

    pub(crate) fn send(&self, control: Control) {
        let _ = self.control.send(control);
    }

    /// Waits until the call is connected or has ended.
    pub(crate) async fn settled(&self) -> CallState {
        let mut state = self.state.clone();
        match state
            .wait_for(|state| matches!(state, CallState::Connected | CallState::Disconnected(_)))
            .await
        {
            Ok(state) => state.clone(),
            Err(_) => CallState::Disconnected(DisconnectReason::Left),
        }
    }
}

/// A track that is about to start, from [`Call::prepare`].
///
/// Without a change it starts like one of [`Call::play`]: from its beginning,
/// at volume 1.0 and not paused.
#[must_use = "nothing plays until `play` or `play_only` is called"]
pub struct PreparedTrack<'a> {
    call: &'a Call,
    input: Input,
    start: Start,
}

impl fmt::Debug for PreparedTrack<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedTrack")
            .field("guild", &self.call.guild)
            .field("input", &self.input)
            .field("volume", &self.start.volume)
            .field("start_at", &self.start.from)
            .field("paused", &self.start.paused)
            .finish_non_exhaustive()
    }
}

impl PreparedTrack<'_> {
    /// Starts at this volume: 1.0 plays the input as it is, 0.5 at half the
    /// amplitude. See [`TrackHandle::set_volume`].
    pub fn volume(mut self, volume: f32) -> Self {
        self.start.volume = volume;
        self
    }

    /// Starts at `position` instead of the beginning, for example to go on
    /// where a restart interrupted the track.
    ///
    /// Audio that cannot be sought, such as a radio stream, starts where it
    /// always does. [`TrackHandle::seek`] tells whether a jump worked.
    pub fn start_at(mut self, position: Duration) -> Self {
        self.start.from = position;
        self
    }

    /// Starts paused: nothing is heard until [`TrackHandle::resume`].
    pub fn paused(mut self) -> Self {
        self.start.paused = true;
        self
    }

    /// Starts the track, mixed with the tracks already playing, as
    /// [`Call::play`] does.
    pub fn play(self) -> TrackHandle {
        self.call.audio.start(self.input, &self.start)
    }

    /// Starts the track and ends every other one, as [`Call::play_only`]
    /// does; that also tells what happens to the songs of the queue.
    pub fn play_only(mut self) -> TrackHandle {
        if let Some(queue) = self.call.queue.get() {
            queue.interrupt();
        }
        self.call.set_paused(false);
        self.start.only = true;
        self.call.audio.start(self.input, &self.start)
    }
}

/// A receiver of a call's events.
#[derive(Debug)]
pub struct CallEvents {
    receiver: broadcast::Receiver<CallEvent>,
    /// Whether the last event was received. The channel itself stays open
    /// as long as a handle of the call exists.
    ended: bool,
}

impl CallEvents {
    /// The next event, or `None` once the call has ended and every event
    /// was received; [`CallEvent::Disconnected`] is the last one. A receiver
    /// that falls far behind skips the oldest events.
    pub async fn next(&mut self) -> Option<CallEvent> {
        while !self.ended {
            match self.receiver.recv().await {
                Ok(event) => {
                    self.ended = matches!(event, CallEvent::Disconnected(_));
                    return Some(event);
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => self.ended = true,
            }
        }
        None
    }
}

/// Starts the driver of a new call.
pub(crate) fn spawn(settings: Settings) -> Call {
    let (control, receiver) = mpsc::unbounded_channel();
    let (mixer, commands) = mpsc::unbounded_channel();
    let (speaking_sender, speaking) = mpsc::unbounded_channel();
    let (state, state_receiver) = watch::channel(CallState::Connecting);
    let (events, _) = broadcast::channel(64);
    let counters = Arc::new(Counters::default());
    let active = Arc::new(AtomicBool::new(false));
    // Undeafened only to receive audio.
    #[cfg(feature = "receive")]
    let deaf = !settings.receive;
    #[cfg(not(feature = "receive"))]
    let deaf = true;
    let own = Arc::new(Own {
        deaf: AtomicBool::new(deaf),
        ..Own::default()
    });
    #[cfg(feature = "dave")]
    let dave = DaveSlot::default();
    #[cfg(feature = "receive")]
    let receive = settings
        .receive
        .then(|| Arc::new(receive::Shared::new(events.clone())));
    let player = player::Settings {
        clock: Arc::clone(&settings.clock),
        runtime: settings.runtime.clone(),
        counters: Arc::clone(&counters),
        events: events.clone(),
        speaking: speaking_sender,
        active: Arc::clone(&active),
    };
    #[cfg(feature = "test-util")]
    if let Some(fake) = &settings.fake {
        fake.play(settings.guild, commands, &mixer, player.events);
    } else {
        player::spawn(player, commands, &settings.mixers);
    }
    #[cfg(not(feature = "test-util"))]
    player::spawn(player, commands, &settings.mixers);
    let call = Call {
        guild: settings.guild,
        control,
        audio: Audio {
            mixer: mixer.clone(),
            tracks: Arc::default(),
        },
        queue: Arc::default(),
        runtime: Handle::current(),
        state: state_receiver,
        events: events.clone(),
        counters,
        own: Arc::clone(&own),
        #[cfg(feature = "receive")]
        receive: receive.clone(),
        #[cfg(feature = "dave")]
        dave: Arc::clone(&dave),
    };
    let driver = Driver {
        settings,
        own,
        control: receiver,
        mixer,
        speaking,
        active,
        state,
        events,
        channel: None,
        target: None,
        session_id: None,
        server: None,
        fresh_server: false,
        connection: None,
        connected_as: None,
        awaiting_channel: true,
        rejoining: false,
        needs_server: false,
        spare_server: None,
        reuse_at: None,
        guess: Guess::None,
        asked: None,
        offline: false,
        joins: Vec::new(),
        before: None,
        established: false,
        up: false,
        waiting: None,
        members: HashSet::new(),
        empty_at: None,
        keepalive: None,
        shut_down: false,
        failed_sessions: 0,
        ready_at: None,
        #[cfg(feature = "receive")]
        members_settle_at: None,
        sink: SinkWatch {
            #[cfg(feature = "receive")]
            receive: receive.clone(),
        },
        #[cfg(feature = "receive")]
        sink_sent: None,
        #[cfg(feature = "receive")]
        receive,
        #[cfg(feature = "receive")]
        receiving: None,
        #[cfg(feature = "dave")]
        dave,
    };
    tokio::spawn(driver.run());
    call
}

struct Driver {
    settings: Settings,
    own: Arc<Own>,
    control: mpsc::UnboundedReceiver<Control>,
    /// The mixer thread.
    mixer: mpsc::UnboundedSender<mixer::Command>,
    /// Speaking flags from the mixer thread.
    speaking: mpsc::UnboundedReceiver<u8>,
    /// Whether the mixer thread is sending audio.
    active: Arc<AtomicBool>,
    state: watch::Sender<CallState>,
    events: broadcast::Sender<CallEvent>,
    /// The channel the bot is in, as Discord told.
    channel: Option<ChannelId>,
    /// The channel the bot should be in: the one of the latest join, or
    /// where it was moved since.
    target: Option<ChannelId>,
    /// The bot's voice session ID from the latest voice state; `None`
    /// while a join or a new main gateway session waits for a new one.
    session_id: Option<String>,
    /// Token and endpoint of the latest voice server; `None` while a move
    /// to another channel waits for the new one.
    server: Option<(String, String)>,
    /// Whether `server` has not been connected to yet.
    fresh_server: bool,
    connection: Option<Connection>,
    /// The session ID and channel `connection` was set up with.
    connected_as: Option<(String, Option<ChannelId>)>,
    /// Whether no voice state with a channel came since the last join to
    /// another channel. Until one does, a state without a channel is the
    /// late answer to an earlier leave, not a disconnect of this call.
    awaiting_channel: bool,
    /// Whether a new main gateway session joins again and no voice state
    /// with a channel came since. One without a channel is then about the
    /// old session.
    rejoining: bool,
    /// Whether a voice state came whose voice server update did not.
    needs_server: bool,
    /// When a voice server update came that belongs to no voice state yet:
    /// the first half of a move, or a new server for the same channel.
    spare_server: Option<Mono>,
    /// When to try the known server after all, because a move brought no
    /// new one.
    reuse_at: Option<Mono>,
    /// Why the server may refuse the connection's token.
    guess: Guess,
    /// When a voice state was sent that asks for a voice server, unless one
    /// came since.
    asked: Option<Mono>,
    /// Whether the guild's shard has no session, so that Discord cannot
    /// answer: `waiting` stands still.
    offline: bool,
    /// The joins that wait for a connection in `target`.
    joins: Vec<u64>,
    /// Where the call was connected before the move under way, until
    /// Discord says that the bot has left there.
    before: Option<Before>,
    /// Whether the call was connected since it was sent to `target`.
    established: bool,
    /// Whether the current voice session is ready.
    up: bool,
    /// Waiting for a new voice server until then; the call ends with the
    /// reason if none comes.
    waiting: Option<(Mono, DisconnectReason)>,
    /// The other users in the call, as the current voice session told.
    members: HashSet<u64>,
    /// When the bot leaves because it is alone.
    empty_at: Option<Mono>,
    /// Keeps the current session's UDP connection open.
    keepalive: Option<Keepalive>,
    /// Whether the mixer thread was told to stop.
    shut_down: bool,
    /// Connections that ended asking for a new session since the last
    /// one that stayed up for [`STABLE_AFTER`].
    failed_sessions: u32,
    /// Since when the current session is ready or resumed.
    ready_at: Option<Mono>,
    /// When the members of a new session are known, so that recordings
    /// forget the users who left while the connection was away.
    #[cfg(feature = "receive")]
    members_settle_at: Option<Mono>,
    #[cfg(feature = "receive")]
    receive: Option<Arc<receive::Shared>>,
    /// Wakes the driver to update whose audio it receives.
    sink: SinkWatch,
    /// The Media Sink Wants last sent in this session; `None` for the
    /// voice server's default (everyone).
    #[cfg(feature = "receive")]
    sink_sent: Option<receive::SinkWants>,
    /// The receive task of the current session.
    #[cfg(feature = "receive")]
    receiving: Option<ReceiveTask>,
    /// The DAVE state of the current session, shared with the handles.
    #[cfg(feature = "dave")]
    dave: DaveSlot,
}

/// Whether a connection was set up with a voice state and a voice server
/// that may not belong together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Guess {
    /// They do.
    None,
    /// The server came alone: a move's voice state may still follow.
    EarlyServer,
    /// The state came alone, and no server followed it.
    OldServer,
}

/// How close together the two halves of a move come: a voice server update
/// older than this belongs to the channel before.
const HALVES_WITHIN: Duration = Duration::from_secs(5);

/// How long a moved call waits for its new voice server before it tries the
/// one it knows.
// discord: voice-connections.mdx, "Retrieving Voice Server Information":
// the token changes with the channel, so the known one should not work.
const REUSE_AFTER: Duration = Duration::from_secs(3);

/// New sessions in a row (each a fresh join for new credentials) that may
/// fail before the call ends with [`DisconnectReason::Unreachable`]; a
/// session that stays up for [`STABLE_AFTER`] starts the count again.
const MAX_NEW_SESSIONS: u32 = 3;

/// How long a session must be up before its end counts as a new problem
/// rather than as one more failure in a row.
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// How long after a new session its voice server has told who is in the
/// channel. It sends the members right after the session is set up, with
/// nothing that marks the last of them.
#[cfg(feature = "receive")]
const MEMBERS_SETTLE: Duration = Duration::from_secs(5);

/// How long the end of a call waits for the mixer thread's closing
/// silence before the voice gateway closes.
const SHUTDOWN_WAIT: Duration = Duration::from_millis(200);

impl Drop for Driver {
    fn drop(&mut self) {
        // Also when the runtime drops the task: the thread must not
        // outlive the call.
        if !self.shut_down {
            let (done, _) = oneshot::channel();
            let _ = self.mixer.send(mixer::Command::Shutdown(done));
        }
    }
}

impl Driver {
    async fn run(mut self) {
        loop {
            let wake = self
                .waiting
                .as_ref()
                .filter(|_| !self.offline)
                .map(|(at, _)| *at)
                .into_iter()
                .chain(self.empty_at)
                .chain(self.reuse_at)
                .chain(self.keepalive.as_ref().map(|keepalive| keepalive.next))
                .min()
                .unwrap_or(Mono::from_nanos(u64::MAX));
            #[cfg(feature = "receive")]
            let wake = self.members_settle_at.map_or(wake, |at| at.min(wake));
            let ended = tokio::select! {
                control = self.control.recv() => match control {
                    Some(control) => self.on_control(control),
                    None => self.finish(DisconnectReason::Left, true),
                },
                Some(flags) = self.speaking.recv() => {
                    self.speak(flags);
                    false
                }
                event = next_event(self.connection.as_mut()) => self.on_connection(event),
                () = self.sink.changed() => {
                    #[cfg(feature = "receive")]
                    self.send_sink_wants();
                    false
                }
                () = self.settings.clock.sleep_until(wake) => self.on_wake(),
            };
            if ended {
                return;
            }
        }
    }

    fn set_state(&self, state: CallState) {
        self.state.send_replace(state);
    }

    fn emit(&self, event: CallEvent) {
        let _ = self.events.send(event);
    }

    /// Marks the call as connected: what the joins waited for.
    fn connected(&mut self) {
        self.up = true;
        self.established = true;
        self.joins.clear();
        self.set_state(CallState::Connected);
        self.emit(CallEvent::Connected);
    }

    /// The voice session is ready, or resumed.
    fn ready(&mut self) {
        if self.awaiting_channel {
            // The one of the channel this call moves away from.
            self.up = true;
        } else {
            self.connected();
        }
    }

    /// Marks the call as reconnecting (if it was connected).
    fn reconnecting(&self) {
        // The borrow ends before the state is written (a held borrow
        // would deadlock the write).
        let connected = *self.state.borrow() == CallState::Connected;
        if connected {
            self.set_state(CallState::Reconnecting);
            self.emit(CallEvent::Reconnecting);
        }
    }

    /// Stops the audio until the next session.
    fn disconnect_audio(&mut self) {
        self.up = false;
        let _ = self.mixer.send(mixer::Command::Disconnect);
        self.keepalive = None;
        self.own.latency.store(0, Ordering::Relaxed);
        #[cfg(feature = "dave")]
        lock(&self.dave).take();
        #[cfg(feature = "receive")]
        {
            self.receiving = None;
            self.members_settle_at = None;
        }
    }

    fn wait_for_server(&mut self, reason: DisconnectReason) {
        self.connection = None;
        self.reuse_at = None;
        self.disconnect_audio();
        let deadline = self.settings.clock.mono() + self.settings.reconnect_timeout;
        self.waiting = Some((deadline, reason));
        self.reconnecting();
    }

    /// Asks for a new voice session and server in the target channel.
    fn ask_again(&mut self) {
        self.asked = Some(self.settings.clock.mono());
        self.send_voice_state(self.target);
    }

    fn send_voice_state(&self, channel: Option<ChannelId>) {
        let Some(sender) = (self.settings.sender)() else {
            return;
        };
        let (mute, deaf) = self.own.flags();
        let state = VoiceStateRequest::to(self.settings.guild, channel);
        if let Err(error) = sender.update_voice_state(state.self_mute(mute).self_deaf(deaf)) {
            tracing::warn!(guild = %self.settings.guild, %error, "could not send the voice state");
        }
    }

    /// Prepares for the join `number` of `channel`.
    fn join(&mut self, channel: ChannelId, number: u64) -> Joining {
        let wanted = self.target == Some(channel);
        let there = wanted && !self.awaiting_channel && self.channel == Some(channel);
        // The first voice state is on its way: a second one could bring a
        // second voice server, and with it a needless new connection.
        let underway = wanted && self.awaiting_channel && !self.joins.is_empty();
        if there && *self.state.borrow() == CallState::Connected {
            return Joining::There;
        }
        if !there && !underway {
            self.move_to(channel);
        }
        // A connection that is there gets ready, or resumes, by itself.
        let connecting = there && self.connection.is_some();
        // An answer that did not come for this long is not coming, for
        // example because the channel was full: ask again.
        let now = self.settings.clock.mono();
        let asked = (self.asked).is_some_and(|at| now < at + self.settings.join_timeout);
        let send = !underway && !connecting && !asked;
        if send {
            self.asked = Some(now);
        }
        self.joins.push(number);
        if send { Joining::Send } else { Joining::Wait }
    }

    /// Goes from the channel the bot is in (if any) to `channel`.
    fn move_to(&mut self, channel: ChannelId) {
        if self.established && !self.awaiting_channel {
            self.before = Some(Before {
                channel: self.channel,
                session_id: self.session_id.take(),
                server: self.server.take(),
            });
        }
        self.target = Some(channel);
        // discord: voice-connections.mdx, "Retrieving Voice Server
        // Information": the answer is a voice state and a voice server
        // update, in either order, and the library "must properly wait for
        // both events". The known ones belong to the old channel: wait for
        // new ones, so the first to arrive does not connect with the other
        // one's stale half.
        self.session_id = None;
        self.server = None;
        self.fresh_server = false;
        self.needs_server = false;
        self.spare_server = None;
        self.reuse_at = None;
        self.awaiting_channel = true;
        self.own.awaiting_udp.store(false, Ordering::Relaxed);
        self.established = false;
        self.asked = None;
        // They wanted another channel.
        self.joins.clear();
        // A deadline of the old channel is not one of this join, which has
        // its own.
        self.waiting = None;
        let connected = *self.state.borrow() == CallState::Connected;
        if connected {
            self.reconnecting();
        } else if self.before.is_none() {
            self.set_state(CallState::Connecting);
        }
    }

    /// Undoes the join `number`, unless another one replaced it or waits for
    /// the same channel. Returns `true` when the call ended.
    fn join_failed(&mut self, number: u64) -> bool {
        let Some(index) = self.joins.iter().position(|join| *join == number) else {
            return false;
        };
        self.joins.swap_remove(index);
        if !self.joins.is_empty() || self.established {
            // A call that lost its connection for a moment goes on trying by
            // itself, up to its own deadline.
            return false;
        }
        let Some(before) = self.before.take() else {
            return self.finish(DisconnectReason::Left, true);
        };
        // discord: voice-connections.mdx: a join of a full channel is not
        // answered. The bot is where it was.
        tracing::debug!(guild = %self.settings.guild, "a move got no answer; the call stays in its channel");
        self.channel = before.channel;
        self.target = before.channel;
        self.session_id = before.session_id;
        self.awaiting_channel = false;
        self.established = true;
        self.asked = None;
        if self.server.is_some() {
            // One that came meanwhile, without a voice state for the move.
            self.fresh_server = true;
            self.connect();
        } else {
            self.server = before.server;
            if self.up {
                self.connected();
            } else if self.connection.is_none() {
                self.wait_for_server(DisconnectReason::Unreachable);
                self.ask_again();
            }
        }
        false
    }

    /// Returns `true` when the call ended.
    fn on_control(&mut self, control: Control) -> bool {
        match control {
            Control::Join {
                channel,
                number,
                ack,
            } => {
                // One that nobody waits for any more is undone by the
                // `JoinFailed` behind it.
                let _ = ack.send(self.join(channel, number));
            }
            Control::JoinFailed { number, done } => {
                let ended = self.join_failed(number);
                let _ = done.send(());
                return ended;
            }
            Control::VoiceState {
                channel,
                session_id,
            } => {
                let Some(channel) = channel else {
                    if self.awaiting_channel || self.rejoining {
                        // The leave of a call that just ended, of the
                        // channel this call moves away from, or of the old
                        // main gateway session, delivered after this join.
                        // Should the bot really be out: there is nothing to
                        // go back to, and the join or its deadline ends.
                        self.before = None;
                        tracing::debug!(guild = %self.settings.guild, "ignored a voice state without a channel while joining");
                        return false;
                    }
                    // Out of voice without a leave from us.
                    return self.finish(DisconnectReason::Kicked, false);
                };
                if self.awaiting_channel
                    && self.channel == Some(channel)
                    && self.target != Some(channel)
                {
                    // Still about the channel this call moves away from (the
                    // bot was muted there, for example).
                    return false;
                }
                self.awaiting_channel = false;
                self.rejoining = false;
                self.before = None;
                self.target = Some(channel);
                let now = self.settings.clock.mono();
                let changed =
                    self.channel != Some(channel) || self.session_id.as_ref() != Some(&session_id);
                if changed {
                    let spare = self
                        .spare_server
                        .take()
                        .is_some_and(|at| now <= at + HALVES_WITHIN);
                    self.needs_server = !spare;
                    // Set up before this state came, with another session or
                    // channel.
                    let outdated = self.server.is_some()
                        && !self.fresh_server
                        && self.connected_as.as_ref().is_some_and(|(session, at)| {
                            *session != session_id || *at != Some(channel)
                        });
                    if outdated && spare {
                        // The voice server update came first: again, with
                        // this state.
                        self.fresh_server = true;
                    } else if outdated {
                        // The known server is the old channel's; the new one
                        // is on its way.
                        self.reconnecting();
                        self.reuse_at = Some(now + REUSE_AFTER);
                    }
                }
                self.channel = Some(channel);
                self.own.channel.store(channel.get(), Ordering::Relaxed);
                self.session_id = Some(session_id);
                self.connect();
            }
            Control::Server { token, endpoint } => match endpoint {
                // discord: voice-connections.mdx, "Retrieving Voice Server
                // Information" and the main gateway's Voice Server Update:
                // a null endpoint means the server is being reallocated.
                None => {
                    // Not to be tried again.
                    self.server = None;
                    self.wait_for_server(DisconnectReason::ServerNotFound);
                }
                // The server the running connection already uses (an
                // update heard twice): nothing to do.
                Some(endpoint)
                    if self.connection.is_some()
                        && self
                            .server
                            .as_ref()
                            .is_some_and(|(known, at)| *known == token && *at == endpoint) => {}
                Some(endpoint) => {
                    self.server = Some((token, endpoint));
                    self.fresh_server = true;
                    self.asked = None;
                    let paired = std::mem::take(&mut self.needs_server);
                    if !paired {
                        self.spare_server = Some(self.settings.clock.mono());
                    }
                    self.connect();
                    if !paired {
                        self.guess = Guess::EarlyServer;
                    }
                }
            },
            Control::Rejoin => {
                // The new main gateway session gives the bot a new voice
                // session ID: wait for it as well as for the server.
                self.session_id = None;
                self.server = None;
                self.fresh_server = false;
                self.needs_server = false;
                self.spare_server = None;
                self.rejoining = true;
                self.offline = false;
                self.before = None;
                self.wait_for_server(DisconnectReason::Unreachable);
                self.ask_again();
            }
            Control::ShardResumed => {
                self.offline = false;
                if let Some((deadline, _)) = &mut self.waiting {
                    // Discord can answer from now on.
                    *deadline = self.settings.clock.mono() + self.settings.reconnect_timeout;
                }
                // An answer that came before the outage was replayed by now:
                // the join never reached Discord.
                let unanswered = self.awaiting_channel || self.asked.is_some();
                if unanswered && self.target.is_some() {
                    self.ask_again();
                }
            }
            Control::ShardOffline => self.offline = true,
            Control::OwnFlags => {
                // Before the first join there is no channel yet: the join
                // carries the flags.
                if self.target.is_some() {
                    self.send_voice_state(self.target);
                }
            }
            Control::Priority => {
                // Without audio the next start of it carries the flag.
                if self.active.load(Ordering::Relaxed) {
                    self.speak(SPEAKING_MICROPHONE);
                }
            }
            Control::ShardClosed => return self.finish(DisconnectReason::ShardClosed, false),
            Control::Leave => return self.finish(DisconnectReason::Left, true),
        }
        false
    }

    /// Connects to a voice server not connected to yet, once the session
    /// ID is known. A new server always gets a fresh session: its token
    /// changed even when the endpoint did not.
    // discord: voice-connections.mdx, "Retrieving Voice Server
    // Information": "you cannot re-use the previous session during a
    // channel change, even if the endpoint remains the same".
    fn connect(&mut self) {
        let (Some(session_id), Some((token, endpoint)), true) =
            (&self.session_id, &self.server, self.fresh_server)
        else {
            return;
        };
        let target = Target {
            endpoint: endpoint.clone(),
            credentials: Credentials {
                server_id: self.settings.guild.to_string(),
                user_id: self.settings.user.to_string(),
                session_id: session_id.clone(),
                token: token.clone(),
            },
            channel_id: self.channel.map_or(0, ChannelId::get),
            plain: self.settings.plain,
        };
        self.fresh_server = false;
        self.reuse_at = None;
        self.guess = Guess::None;
        self.connected_as = Some((session_id.clone(), self.channel));
        self.waiting = None;
        // The new session tells its members again.
        self.members.clear();
        self.empty_at = None;
        self.disconnect_audio();
        #[cfg(feature = "receive")]
        if let Some(receive) = &self.receive {
            receive.clear();
        }
        #[cfg(feature = "test-util")]
        if self.settings.fake.is_some() {
            self.connected();
            return;
        }
        self.reconnecting();
        self.connection = Some(connection::start(
            target,
            Arc::clone(&self.settings.clock),
            Arc::clone(&self.settings.metrics),
        ));
    }

    /// Why there is no connection to the voice server.
    fn unreachable(&self) -> DisconnectReason {
        if self.own.awaits_udp() {
            DisconnectReason::NoUdp
        } else {
            DisconnectReason::Unreachable
        }
    }

    fn on_connection(&mut self, event: Event) -> bool {
        match event {
            // It stays set when the attempt fails, so that a join which gives
            // up between two attempts knows what it waited for.
            Event::Discovering => self.own.awaiting_udp.store(true, Ordering::Relaxed),
            Event::Ready(session) => {
                self.own.awaiting_udp.store(false, Ordering::Relaxed);
                self.ready_at = Some(self.settings.clock.mono());
                #[cfg(feature = "dave")]
                {
                    *lock(&self.dave) = Some(Arc::clone(&session.dave));
                }
                #[cfg(feature = "receive")]
                {
                    self.start_receiving(&session);
                    // A new session starts with the server's default.
                    self.sink_sent = None;
                    self.send_sink_wants();
                    self.members_settle_at = Some(self.settings.clock.mono() + MEMBERS_SETTLE);
                }
                self.keepalive = Some(Keepalive::new(
                    Arc::clone(&session.sender),
                    self.settings.clock.mono(),
                ));
                let _ = self.mixer.send(mixer::Command::Connect(Box::new(session)));
                self.ready();
                self.watch_members();
            }
            Event::Resuming => {
                self.up = false;
                self.reconnecting();
            }
            Event::Latency(latency) => {
                let nanos = u64::try_from(latency.as_nanos()).unwrap_or(u64::MAX);
                self.own.latency.store(nanos.max(1), Ordering::Relaxed);
            }
            Event::Member(event) => {
                match &event {
                    MemberEvent::Connected(users) => {
                        let own = self.settings.user.get();
                        self.members
                            .extend(users.iter().filter(|user| **user != own));
                    }
                    MemberEvent::Disconnected(user) => {
                        self.members.remove(user);
                    }
                    MemberEvent::Speaking { .. } => {}
                }
                self.watch_members();
                #[cfg(feature = "receive")]
                if let Some(receive) = &self.receive
                    && let Some(user) = receive.member(event)
                {
                    self.emit(CallEvent::ClientDisconnect { user });
                }
                #[cfg(not(feature = "receive"))]
                let _ = event;
            }
            Event::Resumed => {
                self.ready_at = Some(self.settings.clock.mono());
                // Whether the server kept the wants across the resume is
                // not documented: send them again.
                #[cfg(feature = "receive")]
                {
                    self.sink_sent = None;
                    self.send_sink_wants();
                }
                self.ready();
                // The resumed session needs the speaking state again.
                if self.active.load(Ordering::Relaxed) {
                    self.speak(SPEAKING_MICROPHONE);
                }
                // The others may have left while the connection was away.
                self.watch_members();
            }
            Event::Closed(action) => {
                self.connection = None;
                match action {
                    CloseAction::Resume | CloseAction::NewSession => {
                        let up_since = self.ready_at.take();
                        let now = self.settings.clock.mono();
                        if up_since.is_some_and(|at| now >= at + STABLE_AFTER) {
                            self.failed_sessions = 0;
                        }
                        self.failed_sessions += 1;
                        if self.failed_sessions > MAX_NEW_SESSIONS {
                            return self.finish(self.unreachable(), true);
                        }
                        // Fresh credentials come from the main gateway.
                        self.server = None;
                        self.fresh_server = false;
                        self.wait_for_server(self.unreachable());
                        self.ask_again();
                    }
                    CloseAction::WaitForServer => {
                        self.wait_for_server(DisconnectReason::ServerNotFound);
                    }
                    CloseAction::CheckVoiceState(reason) => {
                        // Moved or reassigned: a new server is on its way.
                        let reuse_at = self.reuse_at;
                        self.wait_for_server(reason);
                        self.reuse_at = reuse_at;
                    }
                    // The token may be right for the voice state that is
                    // still to come.
                    CloseAction::End(reason @ DisconnectReason::AuthenticationFailed)
                        if self.guess == Guess::EarlyServer =>
                    {
                        self.wait_for_server(reason);
                    }
                    CloseAction::End(reason @ DisconnectReason::AuthenticationFailed)
                        if self.guess == Guess::OldServer =>
                    {
                        self.wait_for_server(reason);
                        self.ask_again();
                    }
                    CloseAction::End(reason) => return self.finish(reason, true),
                }
            }
        }
        false
    }

    fn on_wake(&mut self) -> bool {
        let now = self.settings.clock.mono();
        if let Some(keepalive) = &mut self.keepalive {
            keepalive.tick(now);
        }
        #[cfg(feature = "receive")]
        if self.members_settle_at.is_some_and(|at| now >= at) {
            self.members_settle_at = None;
            if let Some(receive) = &self.receive {
                receive.forget_absent();
            }
        }
        if let Some((deadline, reason)) = &self.waiting
            && !self.offline
            && now >= *deadline
        {
            if self.before.is_none() || self.joins.is_empty() {
                let reason = reason.clone();
                return self.finish(reason, true);
            }
            // The connection was lost while a move is under way. The move
            // has a deadline of its own, after which the call goes back to
            // its channel and asks for a new connection there.
            self.waiting = None;
        }
        if self.reuse_at.is_some_and(|at| now >= at) {
            self.reuse_at = None;
            self.fresh_server = self.server.is_some();
            self.connect();
            self.guess = Guess::OldServer;
        }
        if self.empty_at.is_some_and(|at| now >= at) {
            return self.finish(DisconnectReason::Empty, true);
        }
        false
    }

    /// Starts or stops the time after which the bot leaves an empty
    /// channel. It only starts in a connected call: a session that is
    /// being set up does not know its members yet.
    // discord: opcodes-and-status-codes.mdx, "Voice Opcodes": 11 Clients
    // Connect and 13 Client Disconnect.
    fn watch_members(&mut self) {
        let Some(after) = self.settings.leave_when_empty else {
            return;
        };
        if !self.members.is_empty() {
            self.empty_at = None;
        } else if self.empty_at.is_none() && *self.state.borrow() == CallState::Connected {
            self.empty_at = Some(self.settings.clock.mono() + after);
        }
    }

    /// Starts the receive task of a new session.
    #[cfg(feature = "receive")]
    fn start_receiving(&mut self, session: &connection::Session) {
        let Some(receive) = &self.receive else {
            return;
        };
        #[cfg(feature = "dave")]
        let Some(connection) = &self.connection else {
            return;
        };
        let started = receive::task::spawn(receive::task::Settings {
            socket: match session.sender.try_clone() {
                Ok(socket) => socket,
                Err(error) => {
                    tracing::warn!(%error, "could not receive voice: the socket cannot be shared");
                    return;
                }
            },
            cipher: Arc::clone(&session.cipher),
            #[cfg(feature = "dave")]
            dave: Arc::clone(&session.dave),
            shared: Arc::clone(receive),
            clock: Arc::clone(&self.settings.clock),
            #[cfg(feature = "dave")]
            connection: connection.commands.clone(),
        });
        match started {
            Ok(task) => self.receiving = Some(task),
            Err(error) => tracing::warn!(%error, "could not start receiving voice"),
        }
    }

    /// Tells the voice server whose audio to send, when that changed
    /// since the last time in this session.
    #[cfg(feature = "receive")]
    fn send_sink_wants(&mut self) {
        let (Some(receive), Some(connection)) = (&self.receive, &self.connection) else {
            return;
        };
        let wants = receive.sink_wants();
        let unchanged = match &self.sink_sent {
            Some(sent) => *sent == wants,
            None => wants.is_default(),
        };
        if unchanged {
            return;
        }
        let payload = crate::gateway::payload::media_sink_wants(wants.everyone, &wants.wanted);
        let _ = connection.commands.send(Command::MediaSinkWants(payload));
        self.sink_sent = Some(wants);
    }

    /// Sends a speaking state for the mixer thread, with the priority flag
    /// if the call has it.
    fn speak(&self, mut flags: u8) {
        if flags != 0 && self.own.priority.load(Ordering::Relaxed) {
            flags |= SPEAKING_PRIORITY;
        }
        if let Some(connection) = &self.connection {
            let _ = connection.commands.send(Command::Speaking(flags));
        }
    }

    /// Ends the call; `leave` also takes the bot out of the channel.
    fn finish(&mut self, reason: DisconnectReason, leave: bool) -> bool {
        // The mixer thread sends its closing silence and ends the tracks
        // before the voice gateway closes.
        let (done, finished) = oneshot::channel();
        let _ = self.mixer.send(mixer::Command::Shutdown(done));
        self.shut_down = true;
        #[cfg(feature = "receive")]
        {
            self.receiving = None;
        }
        #[cfg(feature = "dave")]
        lock(&self.dave).take();
        if leave {
            self.send_voice_state(None);
        }
        self.own.channel.store(0, Ordering::Relaxed);
        self.own.latency.store(0, Ordering::Relaxed);
        self.set_state(CallState::Disconnected(reason.clone()));
        let on_end = std::mem::replace(&mut self.settings.on_end, Box::new(|| {}));
        on_end();
        let connection = self.connection.take();
        let clock = Arc::clone(&self.settings.clock);
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = finished => {}
                () = clock.sleep(SHUTDOWN_WAIT) => {}
            }
            // The last event: after the ends of the tracks.
            let _ = events.send(CallEvent::Disconnected(reason));
            drop(connection);
        });
        true
    }
}

/// The next event of `connection`, or never without one.
async fn next_event(connection: Option<&mut Connection>) -> Event {
    match connection {
        Some(connection) => {
            connection
                .events
                .recv()
                .await
                .unwrap_or(Event::Closed(CloseAction::End(
                    DisconnectReason::Unreachable,
                )))
        }
        None => std::future::pending().await,
    }
}
