//! The session state machine of one shard, without IO.
//!
//! The IO task feeds it what happens on the socket (opened, a frame arrived,
//! closed) and the time; it answers with what to send, when to wake up and
//! when the connection has to be replaced. Keeping the protocol here, apart
//! from the socket, makes every rule testable with a fake clock.

use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Mono;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use serde::Deserialize;

use super::command::BotPresence;
use super::governor::Failure;
use super::heartbeat::{Beat, Heartbeat, SeqCheck, Sequence};
use super::outbound::{GatewayCommandError, MAX_PAYLOAD, Outbound, Sender};
use super::peek::Peeked;

/// The gateway API version RDA speaks.
pub const API_VERSION: u8 = 10;

/// How long to wait for HELLO after the socket opened.
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait for READY after IDENTIFY.
const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// After RESUME: how long the connection may stay completely silent.
const RESUME_SILENCE: Duration = Duration::from_secs(15);
/// From how large a forward jump of the clock the machine is taken to have
/// been suspended, so that the connection is probably dead without having
/// noticed. A step of the clock below it is a correction.
pub(crate) const SUSPENDED_AFTER: Duration = Duration::from_secs(10);

/// A shard's position: its number and the total shard count.
///
/// Always valid: `total` is at least 1 and `number` is below it, as
/// Discord requires (it closes a connection that identifies with another
/// pair with close code 4010, "Invalid shard"). Build one with
/// [`ShardId::new`], or use [`ShardId::SINGLE`] for a bot that runs one
/// shard.
// discord: developers/events/gateway.mdx, "Sharding": `shard_id` is in
// `0..num_shards`; close code 4010 for an invalid shard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShardId {
    pub(crate) number: u32,
    pub(crate) total: u32,
}

impl ShardId {
    /// The only shard of a bot that runs one shard: number 0 of 1.
    pub const SINGLE: Self = Self {
        number: 0,
        total: 1,
    };

    /// Shard `number` of `total`; `None` when `total` is 0 or `number`
    /// is not below it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_gateway::shard::session::ShardId;
    ///
    /// let shard = ShardId::new(2, 4).unwrap();
    /// assert_eq!((shard.number(), shard.total()), (2, 4));
    /// assert_eq!(ShardId::new(4, 4), None);
    /// assert_eq!(ShardId::new(0, 0), None);
    /// ```
    #[must_use]
    pub const fn new(number: u32, total: u32) -> Option<Self> {
        if number < total {
            Some(Self { number, total })
        } else {
            None
        }
    }

    /// The shard's number, below [`total`](Self::total).
    #[must_use]
    pub const fn number(self) -> u32 {
        self.number
    }

    /// How many shards the bot runs, at least 1.
    #[must_use]
    pub const fn total(self) -> u32 {
        self.total
    }
}

/// What a session needs to identify.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SessionConfig {
    /// The bot token.
    pub token: Token,
    /// The shard this session belongs to.
    pub shard: ShardId,
    /// The gateway intents to request.
    pub intents: Intents,
    /// Member count above which a guild's offline members are not sent;
    /// clamped to `50..=250`.
    pub large_threshold: u16,
    /// The presence to identify with; `None` (the default) lets Discord
    /// show the bot as online without an activity. A presence sent later
    /// to the running shard replaces it, so a new session keeps the
    /// latest presence.
    pub presence: Option<BotPresence>,
    /// The library name Discord is told on IDENTIFY (the connection
    /// properties `browser` and `device`). The default is `rda`; a library
    /// built on this crate puts its own name here. It is not a way to look
    /// like one of Discord's own apps, which bots must not do.
    // discord: developers/events/gateway-events.mdx, "Identify Connection
    // Properties": "Your library name".
    pub library_name: String,
}

impl SessionConfig {
    /// A configuration with the default large threshold (50).
    pub fn new(token: Token, shard: ShardId, intents: Intents) -> Self {
        Self {
            token,
            shard,
            intents,
            large_threshold: 50,
            presence: None,
            library_name: "rda".to_owned(),
        }
    }
}

/// Where the connection stands.
///
/// Not part of the public API.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Phase {
    /// No socket.
    Disconnected,
    /// The socket is open; HELLO has not arrived.
    AwaitingHello,
    /// HELLO arrived and there is no session: waiting for the identify queue.
    AwaitingIdentify,
    /// IDENTIFY was sent; waiting for READY.
    Identifying,
    /// RESUME was sent; replayed events are arriving.
    Resuming,
    /// READY or RESUMED arrived.
    Connected,
}

/// What the IO task has to do after a frame.
///
/// Not part of the public API.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Step {
    /// Nothing.
    None,
    /// Send this payload now (already counted in the command limit).
    Send(Bytes),
    /// Wait for the identify queue, then call [`Session::identify`].
    Identify,
    /// A dispatch for the pipeline.
    Dispatch,
    /// Replace the connection: close with `code` and report `failure` to the
    /// governor.
    #[non_exhaustive]
    Reconnect {
        /// The close code to send.
        code: u16,
        /// What to tell the governor.
        failure: Failure,
    },
}

/// A frame that does not follow the protocol (missing or broken `d`).
///
/// Not part of the public API.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError(&'static str);

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the gateway sent an invalid {} payload", self.0)
    }
}

impl std::error::Error for ProtocolError {}

/// A session that can be resumed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Resumable {
    id: String,
    url: Option<String>,
}

/// The session state of one shard.
///
/// Not part of the public API.
#[doc(hidden)]
#[derive(Debug)]
pub struct Session {
    config: SessionConfig,
    phase: Phase,
    resumable: Option<Resumable>,
    seq: Sequence,
    /// How the last dispatch's sequence number followed the one before.
    seq_check: SeqCheck,
    heartbeat: Option<Heartbeat>,
    outbound: Option<Outbound>,
    /// When the current phase times out.
    deadline: Option<Mono>,
}

impl Session {
    /// A session that has never connected.
    pub fn new(config: SessionConfig) -> Self {
        Self {
            config,
            phase: Phase::Disconnected,
            resumable: None,
            seq: Sequence::default(),
            seq_check: SeqCheck::Next,
            heartbeat: None,
            outbound: None,
            deadline: None,
        }
    }

    /// Where the connection stands.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Whether a session to resume exists.
    pub fn can_resume(&self) -> bool {
        self.resumable.is_some() && self.seq.last().is_some()
    }

    /// The last received sequence number.
    pub fn sequence(&self) -> Option<u64> {
        self.seq.last()
    }

    /// The ID of the session to resume, if there is one.
    pub fn session_id(&self) -> Option<&str> {
        self.resumable.as_ref().map(|session| session.id.as_str())
    }

    /// The resume URL of the session, if there is a session and its URL
    /// was not dropped after a failed connection.
    pub fn resume_url(&self) -> Option<&str> {
        self.resumable.as_ref()?.url.as_deref()
    }

    /// Takes over session `session_id` from an earlier connection or
    /// process: the next connection goes to `resume_url` (the base URL if
    /// `None`) and sends RESUME with `seq`, so Discord replays every event
    /// after it. If Discord refuses, the session identifies as usual.
    ///
    /// Only call it while disconnected, before the first connection.
    pub fn restore(&mut self, session_id: String, resume_url: Option<String>, seq: u64) {
        self.resumable = Some(Resumable {
            id: session_id,
            url: resume_url,
        });
        self.seq.reset();
        let _ = self.seq.observe(seq);
    }

    /// How the sequence number of the last dispatch followed the one before.
    pub(crate) fn seq_check(&self) -> SeqCheck {
        self.seq_check
    }

    /// The heartbeat round trip, once measured on this connection.
    pub fn latency(&self) -> Option<Duration> {
        self.heartbeat.as_ref().and_then(Heartbeat::latency)
    }

    /// The URL to connect to: the session's resume URL when resuming, `base`
    /// otherwise, with the version, encoding and `compress` query appended.
    pub fn url(&self, base: &str, compress: Option<&str>) -> String {
        let host = match &self.resumable {
            Some(Resumable { url: Some(url), .. }) if self.can_resume() => url.as_str(),
            _ => base,
        };
        let mut url = format!(
            "{}/?v={API_VERSION}&encoding=json",
            host.trim_end_matches('/')
        );
        if let Some(compress) = compress {
            url.push_str("&compress=");
            url.push_str(compress);
        }
        url
    }

    /// The presence the next IDENTIFY carries.
    pub(crate) fn presence(&self) -> Option<&BotPresence> {
        self.config.presence.as_ref()
    }

    /// Replaces the presence the next IDENTIFY carries.
    pub fn set_presence(&mut self, presence: Option<BotPresence>) {
        self.config.presence = presence;
    }

    /// Takes a slot of the outgoing limit for a user command at `now`.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::SessionInactive`] unless the session is connected
    /// (READY or RESUMED arrived), and [`GatewayCommandError::RateLimited`] when
    /// the user share of the window is used up.
    pub(crate) fn acquire_user(&mut self, now: Mono) -> Result<(), GatewayCommandError> {
        match &mut self.outbound {
            Some(outbound) if self.phase == Phase::Connected => {
                outbound.try_acquire(Sender::User, now)
            }
            _ => Err(GatewayCommandError::SessionInactive),
        }
    }

    /// How many user commands the outgoing limit lets through at `now`.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::SessionInactive`] unless the session is
    /// connected.
    pub(crate) fn commands_left(&self, now: Mono) -> Result<u32, GatewayCommandError> {
        match &self.outbound {
            Some(outbound) if self.phase == Phase::Connected => {
                Ok(outbound.left(Sender::User, now))
            }
            _ => Err(GatewayCommandError::SessionInactive),
        }
    }

    /// Drops the session so the next connection identifies, for when the
    /// governor decided to identify although a session exists.
    pub fn forget(&mut self) {
        self.resumable = None;
        self.seq.reset();
    }

    /// Counts the events after `seq` as not received, so that a resume brings
    /// them again.
    pub(crate) fn go_back_to(&mut self, seq: u64) {
        self.seq.reset();
        let _ = self.seq.observe(seq);
    }

    /// The socket opened at `now`.
    pub fn on_open(&mut self, now: Mono) {
        self.phase = Phase::AwaitingHello;
        self.heartbeat = None;
        self.outbound = None;
        self.deadline = Some(now.saturating_add(HELLO_TIMEOUT));
    }

    /// Whether neither IDENTIFY nor RESUME was sent on the connection yet,
    /// so that its end spends no session start and says nothing about the
    /// session.
    pub(crate) fn is_before_identify(&self) -> bool {
        matches!(self.phase, Phase::AwaitingHello | Phase::AwaitingIdentify)
    }

    /// The connection ended with `failure`. Updates what survives it and
    /// returns whether a session to resume remains.
    pub fn on_close(&mut self, failure: Failure) -> bool {
        self.phase = Phase::Disconnected;
        self.heartbeat = None;
        self.outbound = None;
        self.deadline = None;
        let ends_session = match failure {
            Failure::InvalidSession { resumable } => !resumable,
            // Closed with 1000 on request: Discord invalidated the session.
            Failure::Requested { resume } => !resume,
            // A resume would replay the message that could not be read.
            Failure::Oversized => true,
            Failure::Closed(Some(code)) => {
                matches!(code, 4007 | 4009)
                    || (code == 4003 && !self.can_resume())
                    || (4010..=4014).contains(&code)
                    || code == 4004
            }
            _ => false,
        };
        if ends_session {
            self.resumable = None;
            self.seq.reset();
        } else if matches!(failure, Failure::Connect | Failure::Tls)
            && let Some(resumable) = &mut self.resumable
        {
            // The resume host may be the problem: retry against the base URL.
            resumable.url = None;
        }
        self.can_resume()
    }

    /// Handles one gateway frame. `raw` is the whole frame, `envelope` its
    /// peeked envelope; `jitter` in `[0, 1)` places the first heartbeat.
    ///
    /// # Errors
    ///
    /// [`ProtocolError`] when a control payload's `d` is unusable; the
    /// connection should then be replaced.
    pub fn on_frame(
        &mut self,
        raw: &[u8],
        envelope: &Peeked,
        now: Mono,
        jitter: f64,
    ) -> Result<Step, ProtocolError> {
        if let Some(heartbeat) = &mut self.heartbeat {
            heartbeat.on_frame();
        }
        if self.phase == Phase::Resuming {
            self.deadline = Some(now.saturating_add(RESUME_SILENCE));
        }
        // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
        // "Gateway Opcodes".
        match envelope.op {
            0 => Ok(self.on_dispatch(raw, envelope)),
            1 => Ok(self.heartbeat_payload(now).map_or(Step::None, Step::Send)),
            7 => Ok(Step::Reconnect {
                code: 4000,
                failure: Failure::Reconnect,
            }),
            9 => {
                let resumable = envelope.data(raw) == Some(b"true".as_slice());
                Ok(Step::Reconnect {
                    code: if resumable { 4000 } else { 1000 },
                    failure: Failure::InvalidSession { resumable },
                })
            }
            10 => self.on_hello(raw, envelope, now, jitter),
            11 => {
                if let Some(heartbeat) = &mut self.heartbeat {
                    heartbeat.on_ack(now);
                }
                Ok(Step::None)
            }
            _ => Ok(Step::None),
        }
    }

    fn on_hello(
        &mut self,
        raw: &[u8],
        envelope: &Peeked,
        now: Mono,
        jitter: f64,
    ) -> Result<Step, ProtocolError> {
        #[derive(Deserialize)]
        struct Hello {
            heartbeat_interval: u64,
        }
        let hello: Hello = envelope
            .data(raw)
            .and_then(|d| serde_json::from_slice(d).ok())
            .ok_or(ProtocolError("HELLO"))?;
        let interval = Duration::from_millis(hello.heartbeat_interval.max(1));
        self.heartbeat = Some(Heartbeat::new(interval, now, jitter));
        self.outbound = Some(Outbound::new(interval));
        if self.can_resume() {
            self.phase = Phase::Resuming;
            self.deadline = Some(now.saturating_add(RESUME_SILENCE));
            Ok(self.resume_payload(now).map_or(Step::None, Step::Send))
        } else {
            self.phase = Phase::AwaitingIdentify;
            self.deadline = None;
            Ok(Step::Identify)
        }
    }

    fn on_dispatch(&mut self, raw: &[u8], envelope: &Peeked) -> Step {
        self.seq_check = envelope
            .seq
            .map_or(SeqCheck::Next, |seq| self.seq.observe(seq));
        let name = envelope.event_name(raw);
        // RESUMED ends the replay whatever its number is: when nothing was
        // missed it may repeat the last one, and dropping it as a duplicate
        // would leave the shard resuming until the connection counts as dead.
        // discord: discord-api-docs developers/events/gateway.mdx, "Resuming"
        // (a RESUMED event signals that all missed events were replayed).
        if self.seq_check == SeqCheck::Duplicate && name != Some(b"RESUMED".as_slice()) {
            return Step::None;
        }
        match name {
            Some(b"READY") => {
                #[derive(Deserialize)]
                struct Ready {
                    session_id: String,
                    resume_gateway_url: String,
                }
                if let Some(ready) = envelope
                    .data(raw)
                    .and_then(|d| serde_json::from_slice::<Ready>(d).ok())
                {
                    self.resumable = Some(Resumable {
                        id: ready.session_id,
                        url: Some(ready.resume_gateway_url),
                    });
                }
                self.phase = Phase::Connected;
                self.deadline = None;
            }
            Some(b"RESUMED") => {
                self.phase = Phase::Connected;
                self.deadline = None;
            }
            _ => {}
        }
        Step::Dispatch
    }

    /// The IDENTIFY payload, once the identify queue let this shard through
    /// at `now`. `None` while no connection waits for it.
    pub fn identify(&mut self, now: Mono) -> Option<Bytes> {
        if self.phase != Phase::AwaitingIdentify {
            return None;
        }
        self.seq.reset();
        self.resumable = None;
        self.outbound
            .as_mut()?
            .try_acquire(Sender::Session, now)
            .ok()?;
        self.phase = Phase::Identifying;
        self.deadline = Some(now.saturating_add(READY_TIMEOUT));
        let ShardId { number, total } = self.config.shard;
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Identify" and "Identify Connection Properties".
        let mut payload = serde_json::json!({
            "op": 2,
            "d": {
                "token": self.config.token.expose_secret(),
                "properties": {
                    "os": std::env::consts::OS,
                    "browser": self.config.library_name,
                    "device": self.config.library_name,
                },
                "compress": false,
                "large_threshold": self.config.large_threshold.clamp(50, 250),
                "shard": [number, total],
                "intents": self.config.intents.bits(),
            }
        });
        if let Some(presence) = &self.config.presence {
            payload["d"]["presence"] = presence.to_json();
            // An oversized IDENTIFY would be closed with 4002 on every
            // attempt; identifying without the presence is better.
            if payload.to_string().len() > MAX_PAYLOAD {
                tracing::warn!(
                    shard = number,
                    "the presence makes IDENTIFY larger than 4096 bytes; identifying without it"
                );
                if let Some(d) = payload["d"].as_object_mut() {
                    d.remove("presence");
                }
            }
        }
        Some(Bytes::from(payload.to_string()))
    }

    fn resume_payload(&mut self, now: Mono) -> Option<Bytes> {
        let (Some(resumable), Some(seq)) = (&self.resumable, self.seq.last()) else {
            return None;
        };
        self.outbound
            .as_mut()?
            .try_acquire(Sender::Session, now)
            .ok()?;
        let payload = serde_json::json!({
            "op": 6,
            "d": {
                "token": self.config.token.expose_secret(),
                "session_id": resumable.id,
                "seq": seq,
            }
        });
        Some(Bytes::from(payload.to_string()))
    }

    /// A heartbeat (scheduled or asked for with op 1) carrying the last
    /// received sequence number, `null` before the first dispatch.
    fn heartbeat_payload(&mut self, now: Mono) -> Option<Bytes> {
        self.outbound
            .as_mut()?
            .try_acquire(Sender::Heartbeat, now)
            .ok()?;
        let d = self
            .seq
            .last()
            .map_or_else(|| "null".to_owned(), |seq| seq.to_string());
        Some(Bytes::from(format!(r#"{{"op":1,"d":{d}}}"#)))
    }

    /// When [`poll`](Self::poll) next has something to do.
    pub fn next_wake(&self) -> Option<Mono> {
        let beat = self.heartbeat.as_ref().map(Heartbeat::due);
        match (beat, self.deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Runs the timers at `now`: a phase timeout, a due heartbeat or a
    /// zombie connection.
    pub fn poll(&mut self, now: Mono) -> Step {
        if let Some(deadline) = self.deadline
            && now >= deadline
        {
            self.deadline = None;
            let failure = match self.phase {
                Phase::Resuming => Failure::Zombie,
                // The IDENTIFY went out: it may have used a session start.
                Phase::Identifying => Failure::Unready,
                _ => Failure::Connect,
            };
            return Step::Reconnect {
                code: 4000,
                failure,
            };
        }
        let Some(heartbeat) = &mut self.heartbeat else {
            return Step::None;
        };
        // Where monotonic time goes on while the machine sleeps (Windows),
        // a suspend is no clock jump: it shows as a heartbeat that is late
        // by a whole interval. Discord has given the connection up by then.
        let late = now.saturating_duration_since(heartbeat.due());
        if self.phase == Phase::Connected && late >= heartbeat.interval().max(SUSPENDED_AFTER) {
            return Step::Reconnect {
                code: 4000,
                failure: Failure::ClockJumped,
            };
        }
        match heartbeat.poll(now) {
            Beat::Wait => Step::None,
            Beat::Zombie => Step::Reconnect {
                code: 4000,
                failure: Failure::Zombie,
            },
            Beat::Send => self.heartbeat_payload(now).map_or(Step::None, Step::Send),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::peek::peek;
    use super::*;

    fn at(ms: u64) -> Mono {
        Mono::from_nanos(ms * 1_000_000)
    }

    fn session() -> Session {
        let token = Token::new("abc.def").unwrap();
        Session::new(SessionConfig::new(
            token,
            ShardId::new(1, 4).unwrap(),
            Intents::GUILDS,
        ))
    }

    fn feed(session: &mut Session, frame: &str, now: Mono) -> Step {
        let envelope = peek(frame.as_bytes()).unwrap();
        session
            .on_frame(frame.as_bytes(), &envelope, now, 0.0)
            .unwrap()
    }

    fn text(step: &Step) -> String {
        match step {
            Step::Send(bytes) => String::from_utf8(bytes.to_vec()).unwrap(),
            other => panic!("expected a send, got {other:?}"),
        }
    }

    const HELLO: &str = r#"{"op":10,"s":null,"t":null,"d":{"heartbeat_interval":1000}}"#;
    const READY: &str = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"sess","resume_gateway_url":"wss://resume.example","guilds":[]}}"#;

    #[test]
    fn a_heartbeat_far_too_late_means_the_machine_slept() {
        let mut session = session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        feed(&mut session, READY, at(0));
        let late = |by| at(1000).saturating_add(SUSPENDED_AFTER).saturating_add(by);
        assert_eq!(
            session.poll(late(Duration::ZERO)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::ClockJumped
            }
        );
        assert!(session.on_close(Failure::ClockJumped), "it resumes");
    }

    #[test]
    fn identify_then_ready_then_resume_after_a_drop() {
        let mut session = session();
        assert_eq!(
            session.url("wss://gateway.example/", Some("zlib-stream")),
            "wss://gateway.example/?v=10&encoding=json&compress=zlib-stream"
        );
        session.on_open(at(0));
        assert_eq!(feed(&mut session, HELLO, at(10)), Step::Identify);
        let identify = String::from_utf8(session.identify(at(20)).unwrap().to_vec()).unwrap();
        assert!(
            identify.contains(r#""shard":[1,4]"#) && identify.contains(r#""token":"abc.def""#),
            "{identify}"
        );
        assert_eq!(feed(&mut session, READY, at(30)), Step::Dispatch);
        assert_eq!(session.phase(), Phase::Connected);
        assert_eq!(text(&session.poll(at(1000))), r#"{"op":1,"d":1}"#);

        assert!(
            session.on_close(Failure::Closed(None)),
            "a drop keeps the session"
        );
        assert_eq!(
            session.url("wss://gateway.example", None),
            "wss://resume.example/?v=10&encoding=json"
        );
        session.on_open(at(2000));
        let resume = text(&feed(&mut session, HELLO, at(2010)));
        assert!(
            resume.contains(r#""op":6"#)
                && resume.contains(r#""session_id":"sess""#)
                && resume.contains(r#""seq":1"#),
            "{resume}"
        );
        assert_eq!(session.phase(), Phase::Resuming);
        feed(
            &mut session,
            r#"{"op":0,"s":2,"t":"RESUMED","d":{}}"#,
            at(2020),
        );
        assert_eq!(session.phase(), Phase::Connected);
    }

    #[test]
    fn a_restored_session_resumes_from_its_sequence_number() {
        let mut session = session();
        session.restore("old".into(), Some("wss://resume.example".into()), 40);
        assert_eq!(
            session.url("wss://gateway.example", None),
            "wss://resume.example/?v=10&encoding=json"
        );
        session.on_open(at(0));
        let resume = text(&feed(&mut session, HELLO, at(0)));
        assert!(
            resume.contains(r#""session_id":"old""#) && resume.contains(r#""seq":40"#),
            "{resume}"
        );
        assert_eq!(
            feed(&mut session, r#"{"op":0,"s":40,"t":"X","d":{}}"#, at(1)),
            Step::None,
            "up to the watermark: not replayed twice"
        );
        assert_eq!(
            feed(&mut session, r#"{"op":0,"s":41,"t":"X","d":{}}"#, at(1)),
            Step::Dispatch
        );
    }

    #[test]
    fn identify_carries_the_latest_presence() {
        use super::super::command::BotActivity;

        let mut session = session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        let plain = String::from_utf8(session.identify(at(0)).unwrap().to_vec()).unwrap();
        assert!(!plain.contains("presence"), "{plain}");

        session.on_close(Failure::InvalidSession { resumable: false });
        session.set_presence(Some(
            BotPresence::online().activity(BotActivity::watching("the logs")),
        ));
        session.on_open(at(10));
        feed(&mut session, HELLO, at(10));
        let identify: serde_json::Value =
            serde_json::from_slice(&session.identify(at(10)).unwrap()).unwrap();
        assert_eq!(
            identify["d"]["presence"],
            serde_json::json!({"since": null, "activities": [{"name": "the logs", "type": 3}],
                "status": "online", "afk": false})
        );

        session.on_close(Failure::InvalidSession { resumable: false });
        session.set_presence(Some(
            BotPresence::online().activity(BotActivity::playing("x".repeat(MAX_PAYLOAD))),
        ));
        session.on_open(at(20));
        feed(&mut session, HELLO, at(20));
        let identify: serde_json::Value =
            serde_json::from_slice(&session.identify(at(20)).unwrap()).unwrap();
        assert!(
            identify["d"].get("presence").is_none(),
            "too large: left out"
        );
    }

    #[test]
    fn invalid_sessions_and_session_ending_codes_forget_the_session() {
        let mut session = session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        feed(&mut session, READY, at(0));
        assert_eq!(
            feed(&mut session, r#"{"op":9,"d":false}"#, at(1)),
            Step::Reconnect {
                code: 1000,
                failure: Failure::InvalidSession { resumable: false }
            }
        );
        assert!(!session.on_close(Failure::InvalidSession { resumable: false }));
        assert_eq!(session.sequence(), None);

        let mut session = self::session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        feed(&mut session, READY, at(0));
        assert!(!session.on_close(Failure::Closed(Some(4009))));
    }

    #[test]
    fn connect_failures_drop_only_the_resume_url() {
        let mut session = session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        feed(&mut session, READY, at(0));
        assert!(session.on_close(Failure::Connect));
        assert_eq!(
            session.url("wss://gateway.example", None),
            "wss://gateway.example/?v=10&encoding=json"
        );
    }

    #[test]
    fn timeouts_and_zombies() {
        let mut session = session();
        session.on_open(at(0));
        assert_eq!(session.next_wake(), Some(at(20_000)));
        assert_eq!(
            session.poll(at(20_000)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::Connect
            },
            "no HELLO"
        );

        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        // The first heartbeat is due at once (jitter 0); READY never comes.
        assert_eq!(text(&session.poll(at(0))), r#"{"op":1,"d":null}"#);
        assert_eq!(
            session.poll(at(1000)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::Zombie
            }
        );

        let mut session = self::session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        assert_eq!(
            session.poll(at(15_000)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::Unready
            },
            "no READY"
        );
    }

    #[test]
    fn duplicates_are_dropped_and_op_1_is_answered() {
        let mut session = session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        feed(&mut session, READY, at(0));
        assert_eq!(
            feed(&mut session, r#"{"op":0,"s":1,"t":"X","d":{}}"#, at(1)),
            Step::None
        );
        assert_eq!(
            text(&feed(&mut session, r#"{"op":1,"d":null}"#, at(2))),
            r#"{"op":1,"d":1}"#
        );
        assert_eq!(
            feed(&mut session, r#"{"op":7,"d":null}"#, at(3)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::Reconnect
            }
        );
    }

    /// A session that was READY at sequence number 1 and lost its
    /// connection, on its next one: HELLO arrived and RESUME went out.
    fn resuming() -> Session {
        let mut session = session();
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        session.identify(at(0)).unwrap();
        feed(&mut session, READY, at(0));
        session.on_close(Failure::Closed(None));
        session.on_open(at(0));
        feed(&mut session, HELLO, at(0));
        assert_eq!(session.phase(), Phase::Resuming);
        session
    }

    #[test]
    fn resumed_ends_the_replay_whatever_its_sequence_number() {
        // Nothing was missed and RESUMED repeats the last number, or it has
        // none (a gateway proxy answers a resume itself that way).
        for s in ["1", "null", "2"] {
            let mut session = resuming();
            let resumed = format!(r#"{{"op":0,"s":{s},"t":"RESUMED","d":{{}}}}"#);
            assert_eq!(feed(&mut session, &resumed, at(10)), Step::Dispatch, "{s}");
            assert_eq!(session.phase(), Phase::Connected, "{s}");
            assert_eq!(session.sequence(), Some(if s == "2" { 2 } else { 1 }));
            // No timeout of the resume is left: a quiet connection stays.
            for ms in (100..60_000).step_by(500) {
                match session.poll(at(ms)) {
                    Step::None => {}
                    Step::Send(_) => {
                        feed(&mut session, r#"{"op":11}"#, at(ms));
                    }
                    other => panic!("{other:?} at {ms} ms with {s}"),
                }
            }
        }
    }

    #[test]
    fn a_resume_may_take_long_but_not_be_silent() {
        let mut session = resuming();
        for (seq, ms) in [(2, 14_000), (3, 28_000), (4, 42_000)] {
            let event = format!(r#"{{"op":0,"s":{seq},"t":"X","d":{{}}}}"#);
            assert_eq!(feed(&mut session, &event, at(ms)), Step::Dispatch);
        }
        assert!(matches!(session.poll(at(56_999)), Step::Send(_)));
        assert_eq!(
            session.poll(at(57_000)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::Zombie
            }
        );
        assert!(session.on_close(Failure::Zombie), "and is tried again");
        assert_eq!(session.sequence(), Some(4), "after what was replayed");
    }

    #[test]
    fn an_invalid_session_that_may_be_resumed_is_kept() {
        let mut session = resuming();
        assert_eq!(
            feed(&mut session, r#"{"op":9,"d":true}"#, at(1)),
            Step::Reconnect {
                code: 4000,
                failure: Failure::InvalidSession { resumable: true }
            }
        );
        assert!(session.on_close(Failure::InvalidSession { resumable: true }));
        assert_eq!(session.session_id(), Some("sess"));
        assert_eq!(session.sequence(), Some(1));
    }

    #[test]
    fn every_failure_keeps_or_ends_the_session() {
        // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
        // "Gateway Close Event Codes"; developers/events/gateway.mdx,
        // "Resuming".
        let kept = [
            Failure::Closed(None),
            Failure::Closed(Some(1000)),
            Failure::Closed(Some(1001)),
            Failure::Closed(Some(4000)),
            Failure::Closed(Some(4001)),
            Failure::Closed(Some(4002)),
            Failure::Closed(Some(4003)),
            Failure::Closed(Some(4005)),
            Failure::Closed(Some(4008)),
            Failure::Zombie,
            Failure::Reconnect,
            Failure::Backpressure,
            Failure::Decompress,
            Failure::ClockJumped,
            Failure::Panicked,
            Failure::Requested { resume: true },
        ];
        let ended = [
            Failure::Closed(Some(4004)),
            Failure::Closed(Some(4007)),
            Failure::Closed(Some(4009)),
            Failure::Closed(Some(4010)),
            Failure::Closed(Some(4011)),
            Failure::Closed(Some(4012)),
            Failure::Closed(Some(4013)),
            Failure::Closed(Some(4014)),
            Failure::Oversized,
            Failure::Requested { resume: false },
        ];
        for (failures, keeps) in [(&kept[..], true), (&ended[..], false)] {
            for &failure in failures {
                assert_eq!(resuming().on_close(failure), keeps, "{failure:?}");
            }
        }
    }

    #[test]
    fn a_hello_without_an_interval_is_an_error() {
        for frame in [
            r#"{"op":10,"d":null}"#,
            r#"{"op":10,"d":{}}"#,
            r#"{"op":10,"d":{"heartbeat_interval":-1}}"#,
        ] {
            let mut session = session();
            session.on_open(at(0));
            let envelope = peek(frame.as_bytes()).unwrap();
            let error = session
                .on_frame(frame.as_bytes(), &envelope, at(0), 0.0)
                .unwrap_err();
            assert!(error.to_string().contains("HELLO"), "{error}");
        }
    }
}
