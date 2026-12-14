//! One voice session's websocket: handshake, heartbeats, resume.
//!
//! The task identifies, sets up UDP (IP discovery, Select Protocol), and
//! hands the established [`Session`] to the call's driver. It heartbeats
//! with `seq_ack` and resumes after a resumable close (the UDP socket and
//! key survive a resume). Any other close is reported as a
//! [`CloseAction`] and ends the task; the driver decides what follows.
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "Establishing a Voice Websocket Connection", "Heartbeating",
//! "Establishing a Voice UDP Connection", "Resuming Voice Connection".

use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use rda_base::time::{Clock, Mono};
use rda_rt::tokio::Cancellation;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::mpsc;
use tokio_websockets::{ClientBuilder, CloseCode, MaybeTlsStream, Message, WebSocketStream};

use super::close::{CloseAction, classify};
use super::payload::{self, Credentials, Incoming};
use crate::crypto::{Cipher, Mode};
use crate::error::DisconnectReason;
use crate::udp;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How long a new websocket may take to reach Ready or Resumed.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Consecutive failed connection attempts before the call gives up.
const MAX_FAILURES: u32 = 5;

/// Where and as whom to connect.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    /// `host:port` from `VOICE_SERVER_UPDATE` (no scheme).
    pub(crate) endpoint: String,
    pub(crate) credentials: Credentials,
    /// Use `ws://` instead of `wss://` (the tests' fake server).
    pub(crate) plain: bool,
}

impl Target {
    fn url(&self) -> String {
        // discord: voice-connections.mdx, "Establishing a Voice Websocket
        // Connection": the endpoint has no scheme; the version goes in `v`.
        let scheme = if self.plain { "ws" } else { "wss" };
        format!(
            "{scheme}://{}/?v={}",
            self.endpoint.trim_end_matches('/'),
            payload::VERSION
        )
    }
}

/// An established voice session: what sending audio needs.
#[derive(Clone, Debug)]
pub(crate) struct Session {
    pub(crate) ssrc: u32,
    pub(crate) udp: Arc<UdpSocket>,
    pub(crate) cipher: Arc<Cipher>,
}

/// What the connection tells its driver.
#[derive(Debug)]
pub(crate) enum Event {
    /// The session is set up.
    Ready(Session),
    /// The websocket dropped and is being resumed; UDP keeps working.
    Resuming,
    /// The session was resumed.
    Resumed,
    /// The connection ended; the task has stopped.
    Closed(CloseAction),
}

/// What the driver asks of the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Sends opcode 5 with these flags (0 stops speaking).
    Speaking(u8),
}

/// The handle of a running connection task. Dropping it closes the
/// connection with 1000.
#[derive(Debug)]
pub(crate) struct Connection {
    pub(crate) commands: mpsc::UnboundedSender<Command>,
    pub(crate) events: mpsc::UnboundedReceiver<Event>,
    cancel: Cancellation,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Starts a connection task for `target`.
pub(crate) fn start(target: Target, clock: Arc<dyn Clock>) -> Connection {
    let (commands, command_receiver) = mpsc::unbounded_channel();
    let (event_sender, events) = mpsc::unbounded_channel();
    let cancel = Cancellation::new();
    let task = Task {
        target,
        clock,
        events: event_sender,
        commands: command_receiver,
        cancel: cancel.clone(),
        ssrc: None,
        seq_ack: -1,
        failures: 0,
    };
    tokio::spawn(task.run());
    Connection {
        commands,
        events,
        cancel,
    }
}

/// How one websocket connection ended.
enum Outcome {
    Cancelled,
    /// Closed with this code (`None`: no close frame, or a network error,
    /// or a stalled handshake or heartbeat).
    Closed(Option<u16>),
    /// A problem that no reconnect fixes.
    Fatal(DisconnectReason),
}

struct Task {
    target: Target,
    clock: Arc<dyn Clock>,
    events: mpsc::UnboundedSender<Event>,
    commands: mpsc::UnboundedReceiver<Command>,
    cancel: Cancellation,
    /// Set once Session Description arrived: the session can be resumed.
    ssrc: Option<u32>,
    /// The last sequence number received, -1 for none.
    seq_ack: i64,
    failures: u32,
}

impl Task {
    async fn run(mut self) {
        loop {
            let Ok(builder) = ClientBuilder::new().uri(&self.target.url()) else {
                let _ = self.events.send(Event::Closed(CloseAction::End(
                    DisconnectReason::Unreachable,
                )));
                return;
            };
            let connected = tokio::select! {
                () = self.cancel.cancelled() => return,
                () = self.clock.sleep(HANDSHAKE_TIMEOUT) => None,
                connected = builder.connect() => Some(connected),
            };
            let outcome = match connected {
                Some(Ok((mut socket, _))) => {
                    let outcome = self.drive(&mut socket).await;
                    close(&mut socket).await;
                    outcome
                }
                Some(Err(error)) => {
                    tracing::debug!(%error, "could not connect to the voice server");
                    Outcome::Closed(None)
                }
                None => Outcome::Closed(None),
            };
            let action = match outcome {
                Outcome::Cancelled => return,
                Outcome::Fatal(reason) => CloseAction::End(reason),
                Outcome::Closed(code) => classify(code),
            };
            if action != CloseAction::Resume {
                tracing::debug!(?action, "the voice connection closed");
                let _ = self.events.send(Event::Closed(action));
                return;
            }
            self.failures += 1;
            if self.failures > MAX_FAILURES {
                let _ = self.events.send(Event::Closed(CloseAction::End(
                    DisconnectReason::Unreachable,
                )));
                return;
            }
            if self.ssrc.is_some() {
                let _ = self.events.send(Event::Resuming);
            }
            // 0.5 s, 1 s, 2 s, ...: the first retry is quick, as most
            // drops are one-off.
            let delay = Duration::from_millis(250) * (1 << self.failures.min(6));
            tokio::select! {
                () = self.cancel.cancelled() => return,
                () = self.clock.sleep(delay) => {}
            }
        }
    }

    /// Runs one websocket connection until it ends.
    async fn drive(&mut self, socket: &mut Socket) -> Outcome {
        let first = match self.ssrc {
            Some(_) => payload::resume(&self.target.credentials, self.seq_ack),
            None => payload::identify(&self.target.credentials),
        };
        if send(socket, first).await.is_err() {
            return Outcome::Closed(None);
        }
        let mut handshake = Some(self.clock.mono() + HANDSHAKE_TIMEOUT);
        let mut heartbeat: Option<(Duration, Mono)> = None;
        let mut awaiting_ack = false;
        // The UDP side between Ready and Session Description.
        let mut pending: Option<(u32, Arc<UdpSocket>)> = None;
        loop {
            let deadline = match (handshake, heartbeat) {
                (Some(at), Some((_, next))) => at.min(next),
                (Some(at), None) => at,
                (None, Some((_, next))) => next,
                (None, None) => Mono::from_nanos(u64::MAX),
            };
            let message = tokio::select! {
                () = self.cancel.cancelled() => return Outcome::Cancelled,
                () = self.clock.sleep_until(deadline) => {
                    let now = self.clock.mono();
                    if handshake.is_some_and(|at| now >= at) {
                        tracing::debug!("the voice handshake timed out");
                        return Outcome::Closed(None);
                    }
                    if let Some((interval, next)) = &mut heartbeat && now >= *next {
                        if awaiting_ack {
                            tracing::debug!("the voice gateway did not acknowledge a heartbeat");
                            return Outcome::Closed(None);
                        }
                        let nonce = now.as_nanos() / 1_000_000;
                        if send(socket, payload::heartbeat(nonce, self.seq_ack)).await.is_err() {
                            return Outcome::Closed(None);
                        }
                        awaiting_ack = true;
                        *next = next.saturating_add(*interval);
                    }
                    continue;
                }
                command = self.commands.recv() => {
                    let Some(Command::Speaking(flags)) = command else {
                        // The driver is gone.
                        return Outcome::Cancelled;
                    };
                    if let Some(ssrc) = self.ssrc
                        && send(socket, payload::speaking(flags, ssrc)).await.is_err()
                    {
                        return Outcome::Closed(None);
                    }
                    continue;
                }
                message = poll_fn(|cx| Pin::new(&mut *socket).poll_next(cx)) => message,
            };
            let message = match message {
                Some(Ok(message)) => message,
                Some(Err(error)) => {
                    tracing::debug!(%error, "the voice websocket failed");
                    return Outcome::Closed(None);
                }
                None => return Outcome::Closed(None),
            };
            if let Some((code, reason)) = message.as_close() {
                tracing::debug!(
                    code = u16::from(code),
                    reason,
                    "the voice server closed the connection"
                );
                return Outcome::Closed(Some(u16::from(code)));
            }
            if message.is_binary() {
                // DAVE MLS messages; only their sequence number matters
                // without DAVE.
                if let Some((seq, op, _)) = payload::parse_binary(message.as_payload()) {
                    self.seq_ack = seq;
                    tracing::debug!(op, "ignored a binary voice gateway message");
                }
                continue;
            }
            let Some(text) = message.as_text() else {
                continue;
            };
            let parsed = match payload::parse_text(text) {
                Ok(parsed) => parsed,
                Err(error) => {
                    tracing::warn!(%error, "a voice gateway message could not be read");
                    continue;
                }
            };
            if let Some(seq) = parsed.seq {
                self.seq_ack = seq;
            }
            match parsed.incoming {
                Incoming::Hello { heartbeat_interval } => {
                    let interval = Duration::from_secs_f64(heartbeat_interval.max(1.0) / 1000.0);
                    heartbeat = Some((interval, self.clock.mono() + interval));
                }
                Incoming::HeartbeatAck => awaiting_ack = false,
                Incoming::Ready(ready) => {
                    if self.ssrc.is_some() || pending.is_some() {
                        continue;
                    }
                    let Some(mode) = Mode::choose(&ready.modes) else {
                        return Outcome::Fatal(DisconnectReason::UnsupportedEncryption);
                    };
                    let server = match ready.ip.parse() {
                        Ok(ip) => SocketAddr::new(ip, ready.port),
                        Err(_) => return Outcome::Fatal(DisconnectReason::Unreachable),
                    };
                    let setup = async {
                        let udp = udp::connect(server).await?;
                        let found = udp::discover(&udp, ready.ssrc, &*self.clock).await?;
                        Ok::<_, std::io::Error>((udp, found))
                    };
                    let (udp, (address, port)) = tokio::select! {
                        () = self.cancel.cancelled() => return Outcome::Cancelled,
                        setup = setup => match setup {
                            Ok(setup) => setup,
                            Err(error) => {
                                tracing::debug!(%error, "voice UDP setup failed");
                                return Outcome::Closed(None);
                            }
                        },
                    };
                    let select = payload::select_protocol(&address.to_string(), port, mode.name());
                    if send(socket, select).await.is_err() {
                        return Outcome::Closed(None);
                    }
                    pending = Some((ready.ssrc, Arc::new(udp)));
                }
                Incoming::SessionDescription(description) => {
                    let Some((ssrc, udp)) = pending.take() else {
                        continue;
                    };
                    let cipher = Mode::from_name(&description.mode)
                        .and_then(|mode| Cipher::new(mode, &description.secret_key));
                    let Some(cipher) = cipher else {
                        return Outcome::Fatal(DisconnectReason::UnsupportedEncryption);
                    };
                    self.ssrc = Some(ssrc);
                    self.failures = 0;
                    handshake = None;
                    let session = Session {
                        ssrc,
                        udp,
                        cipher: Arc::new(cipher),
                    };
                    let _ = self.events.send(Event::Ready(session));
                }
                Incoming::Resumed => {
                    self.failures = 0;
                    handshake = None;
                    let _ = self.events.send(Event::Resumed);
                }
                Incoming::DavePrepareTransition {
                    transition_id,
                    protocol_version: 0,
                } => {
                    // A downgrade to transport encryption only: nothing to
                    // prepare.
                    if send(socket, payload::dave_transition_ready(transition_id))
                        .await
                        .is_err()
                    {
                        return Outcome::Closed(None);
                    }
                }
                Incoming::DavePrepareTransition { .. } | Incoming::DavePrepareEpoch { .. } => {
                    tracing::warn!(
                        "the voice server announced a DAVE transition, which this build cannot follow"
                    );
                }
                Incoming::DaveExecuteTransition { .. }
                | Incoming::ClientsConnect { .. }
                | Incoming::ClientDisconnect { .. }
                | Incoming::Other { .. } => {}
            }
        }
    }
}

/// Sends a text message.
async fn send(socket: &mut Socket, text: String) -> Result<(), tokio_websockets::Error> {
    poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx)).await?;
    Pin::new(&mut *socket).start_send(Message::text(text))?;
    poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx)).await
}

/// Closes the websocket with 1000, ignoring errors (it may be gone).
async fn close(socket: &mut Socket) {
    if poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))
        .await
        .is_ok()
        && let Ok(code) = CloseCode::try_from(1000)
    {
        let _ = Pin::new(&mut *socket).start_send(Message::close(Some(code), ""));
    }
    let _ = poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx)).await;
}

#[cfg(test)]
mod tests {
    use rda_rt::tokio::RealClock;
    use serde_json::json;

    use super::*;
    use crate::fake::{FakeVoice, KEY, OnResume, SSRC, until};

    fn target(fake: &FakeVoice) -> Target {
        Target {
            endpoint: fake.endpoint.clone(),
            credentials: Credentials {
                server_id: "7".into(),
                user_id: "42".into(),
                session_id: "session".into(),
                token: "token".into(),
            },
            plain: true,
        }
    }

    async fn next(connection: &mut Connection) -> Event {
        let clock = RealClock::new();
        tokio::select! {
            event = connection.events.recv() => event.expect("the connection task ended"),
            () = clock.sleep(Duration::from_secs(5)) => panic!("no connection event"),
        }
    }

    async fn ready(fake: &FakeVoice) -> (Connection, Session) {
        let mut connection = start(target(fake), Arc::new(RealClock::new()));
        match next(&mut connection).await {
            Event::Ready(session) => (connection, session),
            event => panic!("expected Ready, got {event:?}"),
        }
    }

    #[tokio::test]
    async fn identifies_discovers_and_selects_the_preferred_mode() {
        let fake = FakeVoice::start().await;
        let (connection, session) = ready(&fake).await;
        assert_eq!(session.ssrc, SSRC);
        assert_eq!(session.cipher.mode(), Mode::Aes256Gcm);
        assert_eq!(session.udp.peer_addr().unwrap(), fake.udp);

        let identify = &fake.sent(0)[0]["d"];
        assert_eq!(identify["max_dave_protocol_version"], 0);
        assert_eq!(identify["session_id"], "session");
        let select = &fake.sent(1)[0]["d"]["data"];
        assert_eq!(select["mode"], "aead_aes256_gcm_rtpsize");
        assert_eq!(select["address"], "127.0.0.1");
        assert_eq!(select["port"], session.udp.local_addr().unwrap().port());

        connection.commands.send(Command::Speaking(1)).unwrap();
        until("speaking", || fake.sent(5).len() == 1).await;
        assert_eq!(
            fake.sent(5)[0]["d"],
            json!({"speaking": 1, "delay": 0, "ssrc": SSRC})
        );
        // The key works: a packet sealed with it opens with the server's.
        let server = Cipher::new(Mode::Aes256Gcm, &KEY).unwrap();
        let mut packet = vec![0; 12];
        packet.extend_from_slice(b"x");
        session.cipher.seal(&mut packet, 12, 1).unwrap();
        assert_eq!(server.open(&mut packet, 12).unwrap(), b"x");
    }

    #[tokio::test]
    async fn falls_back_to_xchacha_and_heartbeats_with_seq_ack() {
        let fake = FakeVoice::start().await;
        {
            let mut state = fake.state();
            state.modes = vec!["aead_xchacha20_poly1305_rtpsize"];
            state.heartbeat_ms = 30.0;
        }
        let (_connection, session) = ready(&fake).await;
        assert_eq!(session.cipher.mode(), Mode::XChaCha20Poly1305);
        until("two heartbeats", || fake.sent(3).len() >= 2).await;
        // Session Description carried sequence number 1.
        assert_eq!(fake.sent(3).last().unwrap()["d"]["seq_ack"], 1);
    }

    #[tokio::test]
    async fn resumes_after_a_resumable_close() {
        let fake = FakeVoice::start().await;
        let (mut connection, _session) = ready(&fake).await;
        fake.push(&json!({"op": 5, "seq": 6, "d": {"user_id": "5", "ssrc": 2, "speaking": 1}}));
        for code in [4015, 1001] {
            fake.close(code);
            assert!(matches!(next(&mut connection).await, Event::Resuming));
            assert!(matches!(next(&mut connection).await, Event::Resumed));
        }
        let resumes = fake.sent(7);
        assert_eq!(resumes.len(), 2);
        assert_eq!(
            resumes[0]["d"],
            json!({"server_id": "7", "session_id": "session", "token": "token", "seq_ack": 6})
        );
        assert_eq!(fake.sent(0).len(), 1, "a resume does not identify again");
        assert_eq!(fake.sent(1).len(), 1, "nor select the protocol again");
    }

    #[tokio::test]
    async fn a_failed_resume_asks_for_a_new_session() {
        let fake = FakeVoice::start().await;
        fake.state().on_resume = OnResume::Close(4006);
        let (mut connection, _session) = ready(&fake).await;
        fake.close(4015);
        assert!(matches!(next(&mut connection).await, Event::Resuming));
        assert!(matches!(
            next(&mut connection).await,
            Event::Closed(CloseAction::NewSession)
        ));
    }

    #[tokio::test]
    async fn non_resumable_closes_end_the_connection() {
        let fake = FakeVoice::start().await;
        let (mut connection, _session) = ready(&fake).await;
        fake.close(4014);
        assert!(matches!(
            next(&mut connection).await,
            Event::Closed(CloseAction::CheckVoiceState(DisconnectReason::Kicked))
        ));
        assert!(connection.events.recv().await.is_none(), "the task ended");
        assert_eq!(fake.state().connections, 1, "no reconnect");

        fake.state().on_identify = Some(4017);
        let mut connection = start(target(&fake), Arc::new(RealClock::new()));
        assert!(matches!(
            next(&mut connection).await,
            Event::Closed(CloseAction::End(DisconnectReason::DaveRequired))
        ));
    }

    #[test]
    fn urls_carry_the_version() {
        let mut target = Target {
            endpoint: "sweetwater-12345.discord.media:2048".into(),
            credentials: Credentials {
                server_id: "1".into(),
                user_id: "2".into(),
                session_id: "s".into(),
                token: "t".into(),
            },
            plain: false,
        };
        assert_eq!(
            target.url(),
            "wss://sweetwater-12345.discord.media:2048/?v=8"
        );
        target.plain = true;
        target.endpoint = "127.0.0.1:1/".into();
        assert_eq!(target.url(), "ws://127.0.0.1:1/?v=8");
    }
}
