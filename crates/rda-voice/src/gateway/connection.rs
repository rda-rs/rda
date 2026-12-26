//! One voice session's websocket: handshake, heartbeats, resume.
//!
//! The task identifies, sets up UDP (IP discovery, Select Protocol), and
//! hands the established [`Session`] to the call's driver. It heartbeats
//! with `seq_ack` and resumes after a resumable close (the UDP socket and
//! key survive a resume). Any other close is reported as a
//! [`CloseAction`] and ends the task; the driver decides what follows.
//!
//! With the `dave` feature the task also runs the session's DAVE state:
//! it feeds it the DAVE opcodes, sends its replies, and reports the
//! session as ready once end-to-end encryption can send audio, or after
//! [`DAVE_READY_WAIT`] without a key (a bot alone in a call gets none
//! until someone joins; its frames are dropped until then).
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "Establishing a Voice Websocket Connection", "Heartbeating",
//! "Establishing a Voice UDP Connection", "Resuming Voice Connection".

use std::future::{Future, poll_fn};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
#[cfg(feature = "dave")]
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use rda_base::time::{Clock, Mono};
use rda_rt::tokio::Cancellation;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_websockets::{
    ClientBuilder, CloseCode, Connector, Limits, MaybeTlsStream, Message, WebSocketStream,
};

use super::close::{CloseAction, classify};
use super::payload::{self, Credentials, Incoming, Reply};
use crate::crypto::{Cipher, Mode};
#[cfg(feature = "dave")]
use crate::dave::Dave;
use crate::error::DisconnectReason;
use crate::metrics::Metrics;
use crate::udp;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How long a new websocket may take to reach Ready or Resumed.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long sending one message may take. A send blocked longer means the
/// connection is dead (a stalled TCP stream with a full send buffer).
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long closing the websocket may take.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// The largest websocket message accepted from the voice server. Its
/// messages are small JSON payloads and DAVE's binary MLS messages.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;
/// How long a described session waits for a DAVE key before it is
/// reported as ready anyway. Joining a call with other members takes a
/// round trip through one of them (proposal, commit, welcome); a bot alone
/// in a call has nobody to get a key from.
// An estimate: long enough for the welcome from a member, short enough
// for a join into an empty channel.
const DAVE_READY_WAIT: Duration = Duration::from_secs(2);
/// Consecutive failed attempts to resume (or to set up) a session before
/// the connection asks its driver for a new one.
const MAX_FAILURES: u32 = 5;
/// The wait before the first retry; it doubles with each failure (0.5 s,
/// 1 s, 2 s, ...). Tests retry at once.
const RETRY_BASE: Duration = if cfg!(test) {
    Duration::from_millis(1)
} else {
    Duration::from_millis(250)
};

/// The shortest heartbeat interval followed, whatever Hello says (the
/// tests' fake server asks for a few milliseconds).
const MIN_HEARTBEAT: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(1)
};
/// The longest heartbeat interval followed.
const MAX_HEARTBEAT: Duration = Duration::from_secs(300);
/// The interval for a Hello whose interval is not a number.
// discord: voice-connections.mdx, "Heartbeating": the example Hello
// announces 41250 ms.
const DEFAULT_HEARTBEAT: Duration = Duration::from_millis(41_250);

/// The heartbeat interval of Hello's `heartbeat_interval` (milliseconds,
/// possibly fractional), kept between [`MIN_HEARTBEAT`] and
/// [`MAX_HEARTBEAT`]: a broken or hostile value (negative, huge, infinite
/// or not a number) can neither panic nor flood the voice server.
fn heartbeat_interval(millis: f64) -> Duration {
    if millis.is_nan() {
        return DEFAULT_HEARTBEAT;
    }
    match Duration::try_from_secs_f64(millis / 1000.0) {
        Ok(interval) => interval.clamp(MIN_HEARTBEAT, MAX_HEARTBEAT),
        Err(_) if millis > 0.0 => MAX_HEARTBEAT,
        Err(_) => MIN_HEARTBEAT,
    }
}

/// Where and as whom to connect.
#[derive(Clone, Debug)]
pub(crate) struct Target {
    /// `host:port` from `VOICE_SERVER_UPDATE` (no scheme).
    pub(crate) endpoint: String,
    pub(crate) credentials: Credentials,
    /// The voice channel: the ID of the session's DAVE group.
    #[cfg_attr(not(feature = "dave"), allow(dead_code))]
    pub(crate) channel_id: u64,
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
    /// The UDP socket, connected to the voice server and non-blocking.
    pub(crate) sender: Arc<std::net::UdpSocket>,
    pub(crate) cipher: Arc<Cipher>,
    /// The DAVE state, shared with the connection task, which applies the
    /// MLS messages; the driver encrypts frames with it.
    #[cfg(feature = "dave")]
    pub(crate) dave: Arc<Mutex<Dave>>,
}

/// What the connection tells its driver.
#[derive(Debug)]
pub(crate) enum Event {
    /// Asks the voice server over UDP for the bot's own address; only its
    /// answer leads to [`Ready`](Self::Ready).
    Discovering,
    /// The session is set up.
    Ready(Session),
    /// The websocket dropped and is being resumed; UDP keeps working.
    Resuming,
    /// The session was resumed.
    Resumed,
    /// The voice gateway answered a heartbeat after this time.
    Latency(Duration),
    /// Who is in the call, and which SSRC carries whose audio.
    Member(MemberEvent),
    /// The connection ended; the task has stopped.
    Closed(CloseAction),
}

/// A change of the call's other members.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MemberEvent {
    /// Opcode 11: these users are connected.
    Connected(Vec<u64>),
    /// Opcode 13: this user left.
    Disconnected(u64),
    /// Opcode 5: the audio of `user` comes with `ssrc`.
    Speaking { user: u64, ssrc: u32 },
}

/// What the driver asks of the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Command {
    /// Sends opcode 5 with these flags (0 stops speaking).
    Speaking(u8),
    /// Received frames keep failing to decrypt: rejoin the DAVE group.
    #[cfg(all(feature = "dave", feature = "receive"))]
    RecoverDave,
    /// Sends this opcode 15 (Media Sink Wants) payload.
    #[cfg(feature = "receive")]
    MediaSinkWants(String),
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
pub(crate) fn start(target: Target, clock: Arc<dyn Clock>, metrics: Arc<Metrics>) -> Connection {
    let (commands, command_receiver) = mpsc::unbounded_channel();
    let (event_sender, events) = mpsc::unbounded_channel();
    let cancel = Cancellation::new();
    #[cfg(feature = "dave")]
    let dave = {
        let user_id = target.credentials.user_id.parse().unwrap_or(0);
        Arc::new(Mutex::new(Dave::new(
            user_id,
            target.channel_id,
            Arc::clone(&metrics),
        )))
    };
    let task = Task {
        #[cfg(feature = "dave")]
        dave,
        metrics,
        waiting: None,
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
    metrics: Arc<Metrics>,
    clock: Arc<dyn Clock>,
    events: mpsc::UnboundedSender<Event>,
    commands: mpsc::UnboundedReceiver<Command>,
    cancel: Cancellation,
    /// Set once Session Description arrived: the session can be resumed.
    ssrc: Option<u32>,
    /// The last sequence number received, -1 for none.
    seq_ack: i64,
    failures: u32,
    #[cfg(feature = "dave")]
    dave: Arc<Mutex<Dave>>,
    /// A described session waiting for DAVE to be able to send audio.
    waiting: Option<Session>,
}

impl Task {
    async fn run(mut self) {
        loop {
            let url = self.target.url();
            let connector = match tls_connector(&url) {
                Ok(connector) => connector,
                Err(error) => {
                    tracing::warn!(%error, "cannot set up TLS for the voice connection");
                    self.metrics
                        .increment(rda_base::metrics::TLS_FAILURES_TOTAL, &["setup"]);
                    let _ = self.events.send(Event::Closed(CloseAction::End(
                        DisconnectReason::Unreachable,
                    )));
                    return;
                }
            };
            let Ok(mut builder) = ClientBuilder::new()
                .limits(Limits::default().max_payload_len(Some(MAX_MESSAGE)))
                .uri(&url)
            else {
                let _ = self.events.send(Event::Closed(CloseAction::End(
                    DisconnectReason::Unreachable,
                )));
                return;
            };
            if let Some(connector) = &connector {
                builder = builder.connector(connector);
            }
            let connected = tokio::select! {
                () = self.cancel.cancelled() => return,
                () = self.clock.sleep(HANDSHAKE_TIMEOUT) => None,
                connected = builder.connect() => Some(connected),
            };
            let outcome = match connected {
                Some(Ok((mut socket, _))) => {
                    let outcome = self.drive(&mut socket).await;
                    close(&*self.clock, &mut socket).await;
                    outcome
                }
                Some(Err(error)) => {
                    tracing::debug!(%error, "could not connect to the voice server");
                    self.metrics.connect_failed(&error);
                    Outcome::Closed(None)
                }
                None => Outcome::Closed(None),
            };
            let action = match outcome {
                Outcome::Cancelled => return,
                Outcome::Fatal(reason) => CloseAction::End(reason),
                Outcome::Closed(code) => {
                    // discord: opcodes-and-status-codes.mdx, voice close
                    // event codes: 4017 means the E2EE/DAVE protocol is
                    // required.
                    if code == Some(4017) {
                        self.metrics
                            .increment(rda_base::metrics::VOICE_DAVE_REQUIRED_TOTAL, &[]);
                    }
                    classify(code)
                }
            };
            if action != CloseAction::Resume {
                tracing::debug!(?action, "the voice connection closed");
                let _ = self.events.send(Event::Closed(action));
                return;
            }
            self.failures += 1;
            if self.failures > MAX_FAILURES {
                // The session cannot be resumed (or this voice server not
                // reached): the driver joins again for fresh credentials,
                // which may name another voice server. It bounds how often
                // in a row it does so.
                tracing::debug!("the voice session could not be resumed; asking for a new one");
                let _ = self.events.send(Event::Closed(CloseAction::NewSession));
                return;
            }
            if self.ssrc.is_some() {
                let _ = self.events.send(Event::Resuming);
            }
            // The first retry is quick, as most drops are one-off.
            let delay = RETRY_BASE * (1 << self.failures.min(6));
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
        if send(&*self.clock, socket, first).await.is_err() {
            return Outcome::Closed(None);
        }
        let mut handshake = Some(self.clock.mono() + HANDSHAKE_TIMEOUT);
        let mut heartbeat: Option<(Duration, Mono)> = None;
        // When the heartbeat still waiting for its answer was sent.
        let mut awaiting_ack: Option<Mono> = None;
        // The UDP side between Ready and Session Description.
        let mut pending: Option<(u32, Arc<std::net::UdpSocket>)> = None;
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
                        if let Some(session) = self.waiting.take() {
                            // Frames are dropped until a key arrives.
                            tracing::debug!(
                                "no DAVE key yet; audio is held back until there is one"
                            );
                            handshake = None;
                            let _ = self.events.send(Event::Ready(session));
                            continue;
                        }
                        tracing::debug!("the voice handshake timed out");
                        return Outcome::Closed(None);
                    }
                    if let Some((interval, next)) = &mut heartbeat && now >= *next {
                        if awaiting_ack.is_some() {
                            tracing::debug!("the voice gateway did not acknowledge a heartbeat");
                            return Outcome::Closed(None);
                        }
                        let nonce = now.as_nanos() / 1_000_000;
                        if send(&*self.clock, socket, payload::heartbeat(nonce, self.seq_ack)).await.is_err() {
                            return Outcome::Closed(None);
                        }
                        awaiting_ack = Some(now);
                        *next = next.saturating_add(*interval);
                    }
                    continue;
                }
                command = self.commands.recv() => {
                    match command {
                        Some(Command::Speaking(flags)) => {
                            if let Some(ssrc) = self.ssrc
                                && send(&*self.clock, socket, payload::speaking(flags, ssrc)).await.is_err()
                            {
                                return Outcome::Closed(None);
                            }
                        }
                        #[cfg(feature = "receive")]
                        Some(Command::MediaSinkWants(wants)) => {
                            if send(&*self.clock, socket, wants).await.is_err() {
                                return Outcome::Closed(None);
                            }
                        }
                        #[cfg(all(feature = "dave", feature = "receive"))]
                        Some(Command::RecoverDave) => {
                            let replies = self.dave(|dave, replies| dave.recover(replies));
                            if self.answer(socket, replies, &mut handshake).await.is_err() {
                                return Outcome::Closed(None);
                            }
                        }
                        // The driver is gone.
                        None => return Outcome::Cancelled,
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
                if let Some((seq, op, data)) = payload::parse_binary(message.as_payload()) {
                    self.seq_ack = seq;
                    #[cfg(feature = "dave")]
                    {
                        let replies = self.dave(|dave, replies| dave.on_binary(op, data, replies));
                        if self.answer(socket, replies, &mut handshake).await.is_err() {
                            return Outcome::Closed(None);
                        }
                    }
                    #[cfg(not(feature = "dave"))]
                    {
                        let _ = data;
                        tracing::debug!(op, "ignored a binary voice gateway message");
                    }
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
            #[cfg(feature = "dave")]
            let incoming = match self.on_dave(parsed.incoming) {
                Ok(replies) => {
                    if self.answer(socket, replies, &mut handshake).await.is_err() {
                        return Outcome::Closed(None);
                    }
                    continue;
                }
                Err(incoming) => incoming,
            };
            #[cfg(not(feature = "dave"))]
            let incoming = parsed.incoming;
            match incoming {
                Incoming::Hello { heartbeat_interval } => {
                    let interval = self::heartbeat_interval(heartbeat_interval);
                    heartbeat = Some((interval, self.clock.mono() + interval));
                }
                Incoming::HeartbeatAck => {
                    if let Some(sent) = awaiting_ack.take() {
                        let latency = self.clock.mono().saturating_duration_since(sent);
                        let _ = self.events.send(Event::Latency(latency));
                    }
                }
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
                    let _ = self.events.send(Event::Discovering);
                    let setup = async {
                        let (udp, sender) = udp::connect(server)?;
                        let found = udp::discover(&udp, ready.ssrc, &*self.clock).await?;
                        Ok::<_, std::io::Error>((sender, found))
                    };
                    let (sender, (address, port)) = tokio::select! {
                        () = self.cancel.cancelled() => return Outcome::Cancelled,
                        setup = setup => match setup {
                            Ok(setup) => setup,
                            Err(error) => {
                                tracing::warn!(
                                    %error,
                                    "could not set up the UDP connection to the voice server"
                                );
                                return Outcome::Closed(None);
                            }
                        },
                    };
                    let select = payload::select_protocol(&address.to_string(), port, mode.name());
                    if send(&*self.clock, socket, select).await.is_err() {
                        return Outcome::Closed(None);
                    }
                    pending = Some((ready.ssrc, Arc::new(sender)));
                }
                Incoming::SessionDescription(description) => {
                    let Some((ssrc, sender)) = pending.take() else {
                        continue;
                    };
                    let cipher = Mode::from_name(&description.mode)
                        .and_then(|mode| Cipher::new(mode, &description.secret_key));
                    let Some(cipher) = cipher else {
                        return Outcome::Fatal(DisconnectReason::UnsupportedEncryption);
                    };
                    self.ssrc = Some(ssrc);
                    self.failures = 0;
                    self.waiting = Some(Session {
                        ssrc,
                        sender,
                        cipher: Arc::new(cipher),
                        #[cfg(feature = "dave")]
                        dave: Arc::clone(&self.dave),
                    });
                    #[cfg(feature = "dave")]
                    let replies = self.dave(|dave, replies| {
                        dave.start(description.dave_protocol_version, replies);
                    });
                    #[cfg(not(feature = "dave"))]
                    let replies = Vec::new();
                    if self.answer(socket, replies, &mut handshake).await.is_err() {
                        return Outcome::Closed(None);
                    }
                    if self.waiting.is_some() {
                        handshake = Some(self.clock.mono() + DAVE_READY_WAIT);
                    }
                }
                Incoming::Resumed => {
                    self.failures = 0;
                    if self.waiting.is_some() {
                        // Still waiting for a DAVE key.
                        handshake = Some(self.clock.mono() + DAVE_READY_WAIT);
                    } else {
                        handshake = None;
                        let _ = self.events.send(Event::Resumed);
                    }
                }
                Incoming::DavePrepareTransition {
                    transition_id,
                    protocol_version: 0,
                } => {
                    // A downgrade to transport encryption only: nothing to
                    // prepare.
                    if send(
                        &*self.clock,
                        socket,
                        payload::dave_transition_ready(transition_id),
                    )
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
                Incoming::ClientsConnect { user_ids } => {
                    self.member(MemberEvent::Connected(user_ids));
                }
                Incoming::ClientDisconnect { user_id } => {
                    self.member(MemberEvent::Disconnected(user_id));
                }
                Incoming::Speaking { user_id, ssrc } => {
                    self.member(MemberEvent::Speaking {
                        user: user_id,
                        ssrc,
                    });
                }
                Incoming::DaveExecuteTransition { .. } | Incoming::Other { .. } => {}
            }
        }
    }
}

impl Task {
    fn member(&self, event: MemberEvent) {
        let _ = self.events.send(Event::Member(event));
    }

    /// Runs `apply` on the DAVE state and returns the replies it made.
    #[cfg(feature = "dave")]
    fn dave(&self, apply: impl FnOnce(&mut Dave, &mut Vec<Reply>)) -> Vec<Reply> {
        let mut replies = Vec::new();
        // A poisoned lock (a panic while encrypting a frame) leaves the
        // MLS state intact; carry on with it.
        apply(
            &mut self.dave.lock().unwrap_or_else(PoisonError::into_inner),
            &mut replies,
        );
        replies
    }

    /// Hands a DAVE message to the DAVE state; other messages come back.
    #[cfg(feature = "dave")]
    fn on_dave(&self, incoming: Incoming) -> Result<Vec<Reply>, Incoming> {
        Ok(match incoming {
            Incoming::ClientsConnect { user_ids } => {
                let replies = self.dave(|dave, _| dave.clients_connected(&user_ids));
                self.member(MemberEvent::Connected(user_ids));
                replies
            }
            Incoming::ClientDisconnect { user_id } => {
                let replies = self.dave(|dave, _| dave.client_disconnected(user_id));
                self.member(MemberEvent::Disconnected(user_id));
                replies
            }
            Incoming::DavePrepareTransition {
                transition_id,
                protocol_version,
            } => self.dave(|dave, replies| {
                dave.prepare_transition(transition_id, protocol_version, replies);
            }),
            Incoming::DaveExecuteTransition { transition_id } => {
                self.dave(|dave, _| dave.execute_transition(transition_id))
            }
            Incoming::DavePrepareEpoch {
                protocol_version,
                epoch,
                ..
            } => self.dave(|dave, replies| dave.prepare_epoch(protocol_version, epoch, replies)),
            other => return Err(other),
        })
    }

    /// Sends DAVE's replies, then reports a waiting session as ready once
    /// audio can be sent (at once without DAVE).
    async fn answer(
        &mut self,
        socket: &mut Socket,
        replies: Vec<Reply>,
        handshake: &mut Option<Mono>,
    ) -> Result<(), tokio_websockets::Error> {
        for reply in replies {
            let message = match reply {
                Reply::Text(text) => Message::text(text),
                Reply::Binary(data) => Message::binary(data),
            };
            send_message(&*self.clock, socket, message).await?;
        }
        #[cfg(feature = "dave")]
        let ready = self
            .dave
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .ready_to_send();
        #[cfg(not(feature = "dave"))]
        let ready = true;
        if ready && let Some(session) = self.waiting.take() {
            *handshake = None;
            let _ = self.events.send(Event::Ready(session));
        }
        Ok(())
    }
}

/// Sends a text message.
async fn send(
    clock: &dyn Clock,
    socket: &mut Socket,
    text: String,
) -> Result<(), tokio_websockets::Error> {
    send_message(clock, socket, Message::text(text)).await
}

/// Sends a message, within [`WRITE_TIMEOUT`]; a send that takes longer
/// fails as timed out, and the connection is then dropped.
async fn send_message(
    clock: &dyn Clock,
    socket: &mut Socket,
    message: Message,
) -> Result<(), tokio_websockets::Error> {
    let write = async {
        poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx)).await?;
        Pin::new(&mut *socket).start_send(message)?;
        poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx)).await
    };
    timeout(clock, WRITE_TIMEOUT, write)
        .await
        .unwrap_or_else(|| {
            Err(tokio_websockets::Error::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "sending to the voice server timed out",
            )))
        })
}

/// Closes the websocket with 1000 within [`CLOSE_TIMEOUT`], ignoring
/// errors (it may be gone).
async fn close(clock: &dyn Clock, socket: &mut Socket) {
    let _ = timeout(clock, CLOSE_TIMEOUT, async {
        if poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))
            .await
            .is_ok()
            && let Ok(code) = CloseCode::try_from(1000)
        {
            let _ = Pin::new(&mut *socket).start_send(Message::close(Some(code), ""));
        }
        let _ = poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx)).await;
    })
    .await;
}

/// Runs `future` until it finishes or `duration` passes on `clock`.
async fn timeout<F: Future>(clock: &dyn Clock, duration: Duration, future: F) -> Option<F::Output> {
    tokio::select! {
        output = future => Some(output),
        () = clock.sleep(duration) => None,
    }
}

/// The TLS connector for `url`: RDA's own rustls configuration
/// (`rda_rt::tls`, never rustls's process-wide default) for `wss://`,
/// none for `ws://`.
fn tls_connector(url: &str) -> Result<Option<Connector>, rda_rt::tls::TlsError> {
    let secure = url
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("wss://"));
    if !secure {
        return Ok(None);
    }
    Ok(Some(Connector::Rustls(rda_rt::tls::connector()?)))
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
            channel_id: 9,
            plain: true,
        }
    }

    /// The next event; member changes and the start of the IP discovery are
    /// skipped.
    async fn next(connection: &mut Connection) -> Event {
        let clock = RealClock::new();
        loop {
            let event = tokio::select! {
                event = connection.events.recv() => event.expect("the connection task ended"),
                () = clock.sleep(Duration::from_secs(5)) => panic!("no connection event"),
            };
            if !matches!(event, Event::Member(_) | Event::Discovering) {
                return event;
            }
        }
    }

    async fn ready(fake: &FakeVoice) -> (Connection, Session) {
        let mut connection = start(target(fake), Arc::new(RealClock::new()), Arc::default());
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
        assert_eq!(session.sender.peer_addr().unwrap(), fake.udp);

        let identify = &fake.sent(0)[0]["d"];
        assert_eq!(
            identify["max_dave_protocol_version"],
            payload::MAX_DAVE_PROTOCOL_VERSION
        );
        assert_eq!(identify["session_id"], "session");
        let select = &fake.sent(1)[0]["d"]["data"];
        assert_eq!(select["mode"], "aead_aes256_gcm_rtpsize");
        assert_eq!(select["address"], "127.0.0.1");
        assert_eq!(select["port"], session.sender.local_addr().unwrap().port());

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
    async fn a_failed_name_lookup_is_counted() {
        use rda_base::metrics::{DNS_FAILURES_TOTAL, Registry};

        let fake = FakeVoice::start().await;
        let registry = Arc::new(Registry::new());
        let metrics = Arc::new(Metrics::default());
        assert!(metrics.attach(registry.clone()));
        let mut target = target(&fake);
        // A label of more than 63 characters cannot be looked up, whatever
        // the network of the machine answers.
        target.endpoint = format!("{}.invalid:80", "a".repeat(64));
        let _connection = start(target, Arc::new(RealClock::new()), metrics);
        until("a counted lookup", || {
            registry.value(DNS_FAILURES_TOTAL, &[]).is_some()
        })
        .await;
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
    async fn resumes_that_keep_failing_ask_for_a_new_session() {
        let fake = FakeVoice::start().await;
        // Every resume is closed again with a resumable code.
        fake.state().on_resume = OnResume::Close(4015);
        let (mut connection, _session) = ready(&fake).await;
        fake.close(4015);
        let mut resuming = 0;
        let action = loop {
            match next(&mut connection).await {
                Event::Resuming => resuming += 1,
                Event::Closed(action) => break action,
                event => panic!("unexpected {event:?}"),
            }
        };
        assert_eq!(action, CloseAction::NewSession);
        assert_eq!(resuming, MAX_FAILURES);
        assert_eq!(fake.sent(7).len(), usize::try_from(MAX_FAILURES).unwrap());
        assert!(connection.events.recv().await.is_none(), "the task ended");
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
        let mut connection = start(target(&fake), Arc::new(RealClock::new()), Arc::default());
        assert!(matches!(
            next(&mut connection).await,
            Event::Closed(CloseAction::End(DisconnectReason::DaveRequired))
        ));
    }

    #[cfg(feature = "dave")]
    #[tokio::test]
    async fn a_dave_session_is_ready_once_the_welcome_is_executed() {
        use crate::dave::Frame;
        use crate::fake::dave::Peer;
        use crate::fake::{DAVE_CHANNEL, WELCOME_TRANSITION};

        let fake = FakeVoice::start().await;
        fake.state().dave = Some(Peer::new());
        let mut target = target(&fake);
        target.channel_id = DAVE_CHANNEL;
        let mut connection = start(target, Arc::new(RealClock::new()), Arc::default());
        let Event::Ready(session) = next(&mut connection).await else {
            panic!("expected Ready");
        };
        // Key package, then Transition Ready for the welcome; the execution
        // came before Ready.
        assert_eq!(fake.state().binary[0][0], 26);
        assert_eq!(fake.sent(23)[0]["d"]["transition_id"], WELCOME_TRANSITION);
        {
            let mut dave = session.dave.lock().unwrap();
            assert!(dave.is_encrypting());
            let mut frame = Vec::new();
            assert_eq!(dave.encrypt(b"opus", &mut frame), Frame::Encrypted);
            assert_eq!(fake.state().dave.as_mut().unwrap().decrypt(&frame), b"opus");
        }

        // A resume keeps the DAVE session.
        fake.close(4015);
        assert!(matches!(next(&mut connection).await, Event::Resuming));
        assert!(matches!(next(&mut connection).await, Event::Resumed));
        assert!(session.dave.lock().unwrap().ready_to_send());
    }

    #[cfg(feature = "dave")]
    #[tokio::test]
    async fn a_dave_session_without_a_key_is_ready_after_a_short_wait() {
        use crate::dave::Frame;
        use crate::fake::DAVE_CHANNEL;
        use crate::fake::dave::Peer;

        let fake = FakeVoice::start().await;
        let mut peer = Peer::new();
        // Nobody welcomes the bot: it is alone in the call.
        peer.welcomes = false;
        fake.state().dave = Some(peer);
        let mut target = target(&fake);
        target.channel_id = DAVE_CHANNEL;
        let clock = RealClock::new();
        let started = clock.mono();
        let mut connection = start(target, Arc::new(RealClock::new()), Arc::default());
        let Event::Ready(session) = next(&mut connection).await else {
            panic!("expected Ready");
        };
        assert!(clock.mono().saturating_duration_since(started) >= DAVE_READY_WAIT);
        let mut dave = session.dave.lock().unwrap();
        assert!(!dave.ready_to_send());
        assert_eq!(dave.encrypt(b"opus", &mut Vec::new()), Frame::Drop);
    }

    #[test]
    fn heartbeat_intervals_stay_in_range() {
        assert_eq!(heartbeat_interval(41_250.0), Duration::from_millis(41_250));
        assert_eq!(
            heartbeat_interval(13_750.5),
            Duration::from_micros(13_750_500)
        );
        assert_eq!(heartbeat_interval(0.0), MIN_HEARTBEAT);
        assert_eq!(heartbeat_interval(-5.0), MIN_HEARTBEAT);
        assert_eq!(heartbeat_interval(f64::NEG_INFINITY), MIN_HEARTBEAT);
        assert_eq!(heartbeat_interval(1e300), MAX_HEARTBEAT);
        assert_eq!(heartbeat_interval(f64::INFINITY), MAX_HEARTBEAT);
        assert_eq!(heartbeat_interval(f64::NAN), DEFAULT_HEARTBEAT);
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
            channel_id: 3,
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
