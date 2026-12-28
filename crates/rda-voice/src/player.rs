//! The audio task of a call: paces, mixes, encrypts and sends its audio.
//!
//! The task runs on one of the voice manager's mixer threads
//! ([`MixerPool`]), so a busy or stalled async runtime does not delay
//! frames. Every 20 ms deadline of
//! the [`Pacer`] it asks the [`Mixer`] for a frame, end-to-end encrypts it
//! (DAVE), wraps it in an encrypted RTP packet and hands it to a
//! non-blocking UDP socket. When the audio stops it sends five silence
//! frames and stops speaking.
//!
//! A mixer thread waits on the call's [`Clock`] inside a small runtime of
//! its own (timers only), so its timing does not depend on the
//! application's runtime. A voice manager with a custom clock (a test
//! clock) gives each call a thread of its own that waits on the
//! application's runtime instead, where that clock's timers live.
//!
//! Commands arrive over a channel: from the call's driver (connect,
//! disconnect, shut down) and from the call and track handles (play,
//! pause, seek). Track ends go straight to the call's event channel;
//! speaking changes go to the driver, which owns the voice gateway.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rda_base::time::{Clock, Mono};
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc};

use crate::call::CallEvent;
#[cfg(feature = "dave")]
use crate::dave::Frame;
use crate::gateway::connection::Session;
use crate::gateway::payload::SPEAKING_MICROPHONE;
use crate::mixer::{Command, Mixer};
use crate::pacer::{FRAME, Pacer, Tick};
use crate::pool::MixerPool;
use crate::rtp::{RtpState, SILENCE_FRAME, SILENCE_FRAMES};
use crate::track::TrackEnd;

/// Counters of a call's outgoing audio, written by the mixer thread.
#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub(crate) sent: AtomicU64,
    pub(crate) late: AtomicU64,
    pub(crate) dropped: AtomicU64,
    pub(crate) underrun: AtomicU64,
}

/// What a mixer thread needs.
pub(crate) struct Settings {
    pub(crate) clock: Arc<dyn Clock>,
    /// Run the clock's timers here instead of on a runtime of the
    /// thread's own (custom clocks).
    pub(crate) runtime: Option<Handle>,
    pub(crate) counters: Arc<Counters>,
    pub(crate) events: broadcast::Sender<CallEvent>,
    /// Speaking flags for the driver to send (opcode 5).
    pub(crate) speaking: mpsc::UnboundedSender<u8>,
    /// Whether audio is being sent, for the driver (a resumed session
    /// announces speaking again).
    pub(crate) active: Arc<AtomicBool>,
}

/// Starts the audio task of a call on a thread of `pool` (or, with a
/// custom clock, on a thread of its own), which runs until
/// [`Command::Shutdown`] or until every command sender is gone.
pub(crate) fn spawn(
    settings: Settings,
    commands: mpsc::UnboundedReceiver<Command>,
    pool: &Arc<MixerPool>,
) {
    let spawned = match settings.runtime.clone() {
        Some(handle) => std::thread::Builder::new()
            .name("rda-voice-mixer".to_owned())
            .spawn(move || handle.block_on(Player::new(settings).run(commands)))
            .map(drop),
        None => {
            // The task keeps the pool, and so its thread, until it has
            // sent its closing silence, even when the manager and the
            // call are gone by then.
            let pool_kept = Arc::clone(pool);
            pool.spawn(async move {
                Player::new(settings).run(commands).await;
                drop(pool_kept);
            })
        }
    };
    if let Err(error) = spawned {
        // The commands' receiver is gone with the closure: tracks end at
        // once and the call stays silent.
        tracing::error!(%error, "could not start a voice mixer thread; the call stays silent");
    }
}

/// A connected session and its RTP counters.
struct Transport {
    session: Session,
    rtp: RtpState,
}

/// The state of a mixer thread.
struct Player {
    clock: Arc<dyn Clock>,
    counters: Arc<Counters>,
    events: broadcast::Sender<CallEvent>,
    speaking: mpsc::UnboundedSender<u8>,
    active: Arc<AtomicBool>,
    mixer: Mixer,
    transport: Option<Transport>,
    /// Runs while audio or closing silence is sent.
    pacer: Option<Pacer>,
    /// Silence frames to send when the audio stops.
    silence_left: u8,
    /// The end-to-end encrypted frame.
    #[cfg(feature = "dave")]
    encrypted: Vec<u8>,
    /// The RTP packet.
    packet: Vec<u8>,
}

/// The room reserved for a packet: the largest Opus packet plus RTP,
/// DAVE and transport overhead.
const PACKET_CAPACITY: usize = 4096;

/// A deadline that never comes.
const NEVER: Mono = Mono::from_nanos(u64::MAX);

impl Player {
    fn new(settings: Settings) -> Self {
        Self {
            clock: settings.clock,
            counters: settings.counters,
            events: settings.events,
            speaking: settings.speaking,
            active: settings.active,
            mixer: Mixer::new(),
            transport: None,
            pacer: None,
            silence_left: 0,
            #[cfg(feature = "dave")]
            encrypted: Vec::with_capacity(PACKET_CAPACITY),
            packet: Vec::with_capacity(PACKET_CAPACITY),
        }
    }

    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        // One timer, moved for every frame: creating a sleep allocates.
        let mut sleep = self.clock.sleep_until(NEVER);
        loop {
            let deadline = match (&self.transport, self.pacer) {
                (Some(_), Some(pacer)) => pacer.deadline(),
                _ => NEVER,
            };
            if sleep.deadline() != deadline {
                sleep.reset(deadline);
            }
            tokio::select! {
                command = commands.recv() => match command {
                    Some(Command::Shutdown(done)) => {
                        self.shut_down();
                        let _ = done.send(());
                        return;
                    }
                    Some(command) => self.command(command),
                    None => {
                        self.shut_down();
                        return;
                    }
                },
                () = &mut sleep => {
                    let now = self.clock.mono();
                    if let Some(pacer) = &mut self.pacer {
                        let tick = pacer.tick(now);
                        self.tick(tick);
                    }
                }
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Connect(session) => {
                let mut seed = [0; 6];
                // A failure leaves zeros: any start value is valid.
                let _ = rda_rt::tls::library::rand::SecureRandom::fill(
                    &rda_rt::tls::library::rand::SystemRandom::new(),
                    &mut seed,
                );
                let rtp = RtpState::new(session.ssrc, seed);
                self.transport = Some(Transport {
                    session: *session,
                    rtp,
                });
                // A new session needs Speaking before audio again.
                self.pacer = None;
            }
            Command::Disconnect => {
                self.transport = None;
                self.pacer = None;
                self.active.store(false, Ordering::Relaxed);
            }
            command => self.mixer.command(command),
        }
        self.report_ended();
        self.start_audio();
    }

    /// Emits the ends of the tracks that ended.
    fn report_ended(&mut self) {
        for (track, reason) in self.mixer.drain_ended() {
            let _ = self.events.send(CallEvent::TrackEnd { track, reason });
        }
    }

    fn set_speaking(&self, speaking: bool) {
        self.active.store(speaking, Ordering::Relaxed);
        let flags = if speaking { SPEAKING_MICROPHONE } else { 0 };
        let _ = self.speaking.send(flags);
    }

    /// Starts sending when there is something to play and a session.
    fn start_audio(&mut self) {
        if !self.mixer.has_audio() || self.transport.is_none() {
            return;
        }
        self.silence_left = SILENCE_FRAMES;
        if self.pacer.is_none() {
            // Speaking goes out before the first packet, which follows a
            // frame later.
            // discord: voice-connections.mdx, "Speaking": send at least
            // one Speaking payload before sending voice data.
            self.set_speaking(true);
            #[cfg(not(test))]
            let late_limit = crate::pacer::LATE_LIMIT;
            #[cfg(test)]
            let late_limit = crate::pacer::TEST_LATE_LIMIT;
            self.pacer = Some(Pacer::start(self.clock.mono() + FRAME, late_limit));
        }
    }

    /// The hot path: one frame.
    fn tick(&mut self, tick: Tick) {
        if let Tick::Stalled(missed) = tick {
            if let Some(transport) = &mut self.transport {
                transport.rtp.skip(missed);
            }
            self.counters.late.fetch_add(missed, Ordering::Relaxed);
        }
        let audio = self.mixer.frame();
        let underruns = std::mem::take(&mut self.mixer.underruns);
        if underruns > 0 {
            self.counters
                .underrun
                .fetch_add(underruns, Ordering::Relaxed);
        }
        self.report_ended();
        if audio {
            // Five silence frames follow the audio when it stops.
            self.silence_left = SILENCE_FRAMES;
            if tick == Tick::Late {
                if let Some(transport) = &mut self.transport {
                    transport.rtp.skip(1);
                }
                self.counters.late.fetch_add(1, Ordering::Relaxed);
            } else {
                let frame = std::mem::take(&mut self.mixer.packet);
                self.send(&frame);
                self.mixer.packet = frame;
            }
            return;
        }
        if self.silence_left > 0 {
            self.silence_left -= 1;
            self.send(&SILENCE_FRAME);
            if self.silence_left > 0 {
                return;
            }
        }
        self.pacer = None;
        self.set_speaking(false);
    }

    /// Encrypts and sends one Opus frame.
    fn send(&mut self, opus: &[u8]) {
        let Some(Transport { session, rtp }) = &mut self.transport else {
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
        // A full socket buffer drops the packet; waiting would only make
        // the audio late.
        match session.sender.send(&self.packet) {
            Ok(_) => self.counters.sent.fetch_add(1, Ordering::Relaxed),
            Err(_) => self.counters.dropped.fetch_add(1, Ordering::Relaxed),
        };
    }

    /// Ends the audio: closing silence when it was playing, then every
    /// track ends.
    fn shut_down(&mut self) {
        if self.pacer.take().is_some() {
            for _ in 0..SILENCE_FRAMES {
                self.send(&SILENCE_FRAME);
            }
        }
        self.mixer.end_all(TrackEnd::Stopped);
        self.report_ended();
        self.active.store(false, Ordering::Relaxed);
    }
}
