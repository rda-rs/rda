//! A call: one guild's voice connection and the audio it plays.
//!
//! Each call has a driver task. It collects the bot's voice session ID and
//! the voice server (token and endpoint), connects once it has both,
//! follows moves and server changes with a fresh session, and sends the
//! current [`OpusSource`] one frame every 20 ms, timed by the
//! [`Clock`]. [`Call`] is the handle to it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_model::gateway::voice::VoiceShardSender;
use rda_model::id::{ChannelId, GuildId, UserId};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

#[cfg(feature = "dave")]
use crate::dave::Frame;
use crate::error::DisconnectReason;
use crate::gateway::close::CloseAction;
use crate::gateway::connection::{self, Command, Connection, Event, Session, Target};
use crate::gateway::payload::{Credentials, SPEAKING_MICROPHONE};
use crate::input::{InputError, OpusSource};
use crate::pacer::{FRAME, Pacer, Tick};
use crate::rtp::{RtpState, SILENCE_FRAME, SILENCE_FRAMES};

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
    /// The call ended for good.
    Disconnected(DisconnectReason),
    /// The playing source ended.
    TrackEnd(TrackEnd),
}

/// Why a source stopped playing.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackEnd {
    /// It had no more frames.
    Finished,
    /// [`Call::stop`] was called.
    Stopped,
    /// [`Call::play_opus`] started another source.
    Replaced,
    /// The source failed.
    Failed(InputError),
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
}

#[derive(Debug, Default)]
struct Counters {
    sent: AtomicU64,
    late: AtomicU64,
    dropped: AtomicU64,
}

/// What the manager and the [`Call`] handle tell a driver.
pub(crate) enum Control {
    /// A join or move to `channel` was sent; answers once the state shows
    /// it.
    Join {
        channel: ChannelId,
        ack: oneshot::Sender<()>,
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
    ShardClosed,
    Play(Box<dyn OpusSource>),
    Stop,
    Pause(bool),
    Leave,
}

/// Where a driver gets the current voice state sender.
pub(crate) type SenderSource = Arc<dyn Fn() -> Option<Arc<dyn VoiceShardSender>> + Send + Sync>;

/// What a driver needs.
pub(crate) struct Settings {
    pub(crate) guild: GuildId,
    pub(crate) user: UserId,
    pub(crate) clock: Arc<dyn Clock>,
    /// How long to wait for a voice server after a disconnect.
    pub(crate) join_timeout: Duration,
    /// Connect with `ws://` (tests).
    pub(crate) plain: bool,
    pub(crate) sender: SenderSource,
    /// Called once when the driver stops.
    pub(crate) on_end: Box<dyn FnOnce() + Send>,
}

/// One guild's voice connection; cheap to clone.
///
/// Get one from [`Voice::join`](crate::Voice::join) or
/// [`Voice::call`](crate::Voice::call). Calls that only send commands
/// (play, stop, pause) do nothing once the call has ended.
#[derive(Clone, Debug)]
pub struct Call {
    guild: GuildId,
    control: mpsc::UnboundedSender<Control>,
    state: watch::Receiver<CallState>,
    events: broadcast::Sender<CallEvent>,
    counters: Arc<Counters>,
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

    /// The counters of the call's outgoing audio.
    pub fn stats(&self) -> CallStats {
        CallStats {
            frames_sent: self.counters.sent.load(Ordering::Relaxed),
            frames_late: self.counters.late.load(Ordering::Relaxed),
            frames_dropped: self.counters.dropped.load(Ordering::Relaxed),
        }
    }

    /// The call's events from now on. Each call of this method makes its
    /// own receiver.
    pub fn events(&self) -> CallEvents {
        CallEvents {
            receiver: self.events.subscribe(),
        }
    }

    /// Plays `source`, replacing what plays now (which ends with
    /// [`TrackEnd::Replaced`]), and resumes a paused call. While the call
    /// is reconnecting the source waits.
    pub fn play_opus(&self, source: impl OpusSource) {
        let _ = self.control.send(Control::Play(Box::new(source)));
    }

    /// Stops the playing source ([`TrackEnd::Stopped`]); five frames of
    /// silence end the audio cleanly.
    pub fn stop(&self) {
        let _ = self.control.send(Control::Stop);
    }

    /// Pauses the source; it continues where it stopped on
    /// [`resume`](Self::resume).
    pub fn pause(&self) {
        let _ = self.control.send(Control::Pause(true));
    }

    /// Resumes a paused source.
    pub fn resume(&self) {
        let _ = self.control.send(Control::Pause(false));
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

/// A receiver of a call's events.
#[derive(Debug)]
pub struct CallEvents {
    receiver: broadcast::Receiver<CallEvent>,
}

impl CallEvents {
    /// The next event, or `None` once the call has ended and every event
    /// was received. A receiver that falls far behind skips the oldest
    /// events.
    pub async fn next(&mut self) -> Option<CallEvent> {
        loop {
            match self.receiver.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// Starts the driver of a new call.
pub(crate) fn spawn(settings: Settings) -> Call {
    let (control, receiver) = mpsc::unbounded_channel();
    let (state, state_receiver) = watch::channel(CallState::Connecting);
    let (events, _) = broadcast::channel(64);
    let counters = Arc::new(Counters::default());
    let call = Call {
        guild: settings.guild,
        control,
        state: state_receiver,
        events: events.clone(),
        counters: Arc::clone(&counters),
    };
    let driver = Driver {
        settings,
        control: receiver,
        state,
        events,
        counters,
        channel: None,
        session_id: None,
        server: None,
        fresh_server: false,
        connection: None,
        transport: None,
        waiting: None,
        source: None,
        paused: false,
        pacer: None,
        silence_left: 0,
        frame: Vec::with_capacity(1500),
        #[cfg(feature = "dave")]
        encrypted: Vec::with_capacity(1500),
        packet: Vec::with_capacity(1500),
    };
    tokio::spawn(driver.run());
    call
}

struct Driver {
    settings: Settings,
    control: mpsc::UnboundedReceiver<Control>,
    state: watch::Sender<CallState>,
    events: broadcast::Sender<CallEvent>,
    counters: Arc<Counters>,
    channel: Option<ChannelId>,
    session_id: Option<String>,
    /// Token and endpoint of the latest voice server.
    server: Option<(String, String)>,
    /// Whether `server` has not been connected to yet.
    fresh_server: bool,
    connection: Option<Connection>,
    transport: Option<(Session, RtpState)>,
    /// Waiting for a new voice server until then; the call ends with the
    /// reason if none comes.
    waiting: Option<(Mono, DisconnectReason)>,
    source: Option<Box<dyn OpusSource>>,
    paused: bool,
    /// Runs while audio or closing silence is sent.
    pacer: Option<Pacer>,
    silence_left: u8,
    frame: Vec<u8>,
    /// The end-to-end encrypted frame.
    #[cfg(feature = "dave")]
    encrypted: Vec<u8>,
    packet: Vec<u8>,
}

impl Driver {
    async fn run(mut self) {
        loop {
            let tick = self
                .transport
                .as_ref()
                .and(self.pacer.map(|p| p.deadline()));
            let wake = [tick, self.waiting.as_ref().map(|(at, _)| *at)]
                .into_iter()
                .flatten()
                .min()
                .unwrap_or(Mono::from_nanos(u64::MAX));
            let ended = tokio::select! {
                control = self.control.recv() => match control {
                    Some(control) => self.on_control(control),
                    None => self.finish(DisconnectReason::Left, true),
                },
                event = next_event(self.connection.as_mut()) => self.on_connection(event),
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

    fn wait_for_server(&mut self, reason: DisconnectReason) {
        self.connection = None;
        self.transport = None;
        self.pacer = None;
        let deadline = self.settings.clock.mono() + self.settings.join_timeout;
        self.waiting = Some((deadline, reason));
        self.reconnecting();
    }

    fn send_voice_state(&self, channel: Option<ChannelId>) {
        let Some(sender) = (self.settings.sender)() else {
            return;
        };
        if let Err(error) = sender.update_voice_state(self.settings.guild, channel, false, true) {
            tracing::warn!(guild = %self.settings.guild, %error, "could not send the voice state");
        }
    }

    /// Returns `true` when the call ended.
    fn on_control(&mut self, control: Control) -> bool {
        match control {
            Control::Join { channel, ack } => {
                if self.channel != Some(channel) {
                    let connected = *self.state.borrow() == CallState::Connected;
                    if connected {
                        self.reconnecting();
                    } else {
                        self.set_state(CallState::Connecting);
                    }
                }
                let _ = ack.send(());
            }
            Control::VoiceState {
                channel,
                session_id,
            } => {
                let Some(channel) = channel else {
                    // Out of voice without a leave from us.
                    return self.finish(DisconnectReason::Kicked, false);
                };
                self.channel = Some(channel);
                self.session_id = Some(session_id);
                self.connect();
            }
            Control::Server { token, endpoint } => match endpoint {
                // discord: voice-connections.mdx, "Retrieving Voice Server
                // Information" and the main gateway's Voice Server Update:
                // a null endpoint means the server is being reallocated.
                None => self.wait_for_server(DisconnectReason::ServerNotFound),
                Some(endpoint) => {
                    self.server = Some((token, endpoint));
                    self.fresh_server = true;
                    self.connect();
                }
            },
            Control::Rejoin => {
                self.fresh_server = false;
                self.wait_for_server(DisconnectReason::Unreachable);
                self.send_voice_state(self.channel);
            }
            Control::ShardClosed => return self.finish(DisconnectReason::ShardClosed, false),
            Control::Play(source) => {
                if self.source.replace(source).is_some() {
                    self.emit(CallEvent::TrackEnd(TrackEnd::Replaced));
                }
                self.paused = false;
                self.start_audio();
            }
            Control::Stop => {
                if self.source.take().is_some() {
                    self.emit(CallEvent::TrackEnd(TrackEnd::Stopped));
                }
                self.silence_left = SILENCE_FRAMES;
            }
            Control::Pause(paused) => {
                self.paused = paused;
                if paused {
                    self.silence_left = SILENCE_FRAMES;
                } else {
                    self.start_audio();
                }
            }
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
        self.waiting = None;
        self.transport = None;
        self.pacer = None;
        self.reconnecting();
        self.connection = Some(connection::start(target, Arc::clone(&self.settings.clock)));
    }

    fn on_connection(&mut self, event: Event) -> bool {
        match event {
            Event::Ready(session) => {
                let mut seed = [0; 6];
                // A failure leaves zeros: any start value is valid.
                let _ = aws_lc_rs::rand::fill(&mut seed);
                let rtp = RtpState::new(session.ssrc, seed);
                self.transport = Some((session, rtp));
                self.set_state(CallState::Connected);
                self.emit(CallEvent::Connected);
                self.start_audio();
            }
            Event::Resuming => self.reconnecting(),
            Event::Resumed => {
                self.set_state(CallState::Connected);
                self.emit(CallEvent::Connected);
                if self.pacer.is_some() {
                    self.speaking(SPEAKING_MICROPHONE);
                }
            }
            Event::Closed(action) => {
                self.connection = None;
                match action {
                    CloseAction::Resume | CloseAction::NewSession => {
                        // Fresh credentials come from the main gateway.
                        self.fresh_server = false;
                        self.wait_for_server(DisconnectReason::Unreachable);
                        self.send_voice_state(self.channel);
                    }
                    CloseAction::WaitForServer => {
                        self.wait_for_server(DisconnectReason::ServerNotFound);
                    }
                    CloseAction::CheckVoiceState(reason) => {
                        // Moved or reassigned: a new server is on its way.
                        self.wait_for_server(reason);
                    }
                    CloseAction::End(reason) => return self.finish(reason, true),
                }
            }
        }
        false
    }

    fn on_wake(&mut self) -> bool {
        let now = self.settings.clock.mono();
        if let Some((deadline, reason)) = &self.waiting
            && now >= *deadline
        {
            let reason = reason.clone();
            return self.finish(reason, true);
        }
        if self.transport.is_some()
            && let Some(pacer) = &mut self.pacer
            && now >= pacer.deadline()
        {
            let tick = pacer.tick(now);
            self.tick(tick);
        }
        false
    }

    fn speaking(&self, flags: u8) {
        if let Some(connection) = &self.connection {
            let _ = connection.commands.send(Command::Speaking(flags));
        }
    }

    /// Starts sending when there is something to play and a session.
    fn start_audio(&mut self) {
        if self.source.is_none() || self.paused || self.transport.is_none() {
            return;
        }
        self.silence_left = 0;
        if self.pacer.is_none() {
            // Speaking goes out before the first packet, which follows a
            // frame later.
            // discord: voice-connections.mdx, "Speaking": send at least
            // one Speaking payload before sending voice data.
            self.speaking(SPEAKING_MICROPHONE);
            self.pacer = Some(Pacer::start(self.settings.clock.mono() + FRAME));
        }
    }

    fn tick(&mut self, tick: Tick) {
        if let Some(source) = self.source.as_mut().filter(|_| !self.paused) {
            self.frame.clear();
            match source.next_frame(&mut self.frame) {
                Ok(true) => {
                    if tick == Tick::Late {
                        if let Some((_, rtp)) = &mut self.transport {
                            rtp.skip();
                        }
                        self.counters.late.fetch_add(1, Ordering::Relaxed);
                    } else {
                        let frame = std::mem::take(&mut self.frame);
                        self.send_packet(&frame);
                        self.frame = frame;
                    }
                    return;
                }
                Ok(false) => {
                    self.source = None;
                    self.emit(CallEvent::TrackEnd(TrackEnd::Finished));
                }
                Err(error) => {
                    self.source = None;
                    self.emit(CallEvent::TrackEnd(TrackEnd::Failed(error)));
                }
            }
            self.silence_left = SILENCE_FRAMES;
        }
        if self.silence_left > 0 {
            self.silence_left -= 1;
            self.send_packet(&SILENCE_FRAME);
            if self.silence_left > 0 {
                return;
            }
        }
        self.pacer = None;
        self.speaking(0);
    }

    fn send_packet(&mut self, opus: &[u8]) {
        let Some((session, rtp)) = &mut self.transport else {
            return;
        };
        // End-to-end encryption first; transport encryption wraps the
        // result.
        // discord: voice-connections.mdx, "Transport Encryption and
        // Sending Voice": transport encryption is still used in E2EE calls.
        #[cfg(feature = "dave")]
        let opus = {
            let frame = session
                .dave
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .encrypt(opus, &mut self.encrypted);
            match frame {
                Frame::Plain => opus,
                Frame::Encrypted => &self.encrypted[..],
                Frame::Drop => {
                    self.counters.dropped.fetch_add(1, Ordering::Relaxed);
                    return;
                }
            }
        };
        if rtp.write(&session.cipher, opus, &mut self.packet).is_err() {
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match session.udp.try_send(&self.packet) {
            Ok(_) => self.counters.sent.fetch_add(1, Ordering::Relaxed),
            Err(_) => self.counters.dropped.fetch_add(1, Ordering::Relaxed),
        };
    }

    /// Ends the call; `leave` also takes the bot out of the channel.
    fn finish(&mut self, reason: DisconnectReason, leave: bool) -> bool {
        // Close the audio cleanly before the connection goes.
        if self.pacer.is_some() {
            for _ in 0..SILENCE_FRAMES {
                self.send_packet(&SILENCE_FRAME);
            }
        }
        self.connection = None;
        self.transport = None;
        if leave {
            self.send_voice_state(None);
        }
        if self.source.take().is_some() {
            self.emit(CallEvent::TrackEnd(TrackEnd::Stopped));
        }
        self.set_state(CallState::Disconnected(reason.clone()));
        self.emit(CallEvent::Disconnected(reason));
        let on_end = std::mem::replace(&mut self.settings.on_end, Box::new(|| {}));
        on_end();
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
