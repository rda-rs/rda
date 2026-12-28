//! One simulated shard: RDA's session state machine and reconnect
//! governor, driven the way the shard IO task drives them, against a fake
//! Discord that lives in the same task.
//!
//! Discord's side of the shard (its session, sequence numbers and the
//! events it holds for a resume) is owned by the shard's task, as only
//! that shard's connections touch it. Frames travel with a fixed one-way
//! latency; nothing goes through a socket.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_gateway::shard::close::CloseAction;
use rda_gateway::shard::governor::{Failure, Governor};
use rda_gateway::shard::peek::peek;
use rda_gateway::shard::session::{Phase, Session, Step};
use rda_store::identify::{IdentifyQueue, IdentifyRequest, MemoryIdentifyQueue};
use tokio::sync::watch;

use super::Scenario;
use super::world::World;

/// Timing shared by every shard.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timing {
    pub(super) latency: Duration,
    pub(super) heartbeat_interval: Duration,
    pub(super) event_interval: Duration,
    pub(super) replay_duplicates: u64,
}

/// What every shard task holds.
#[derive(Clone)]
pub(super) struct Shared {
    pub(super) world: Rc<RefCell<World>>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) queue: Arc<MemoryIdentifyQueue>,
    pub(super) max_concurrency: u16,
    pub(super) timing: Timing,
}

/// A frame from Discord.
#[derive(Clone, Copy, Debug)]
enum Frame {
    Hello,
    Ready {
        session: u32,
    },
    Resumed,
    Event {
        seq: u64,
        id: u64,
    },
    Ack,
    Reconnect,
    Invalid,
    /// The connection drops without a close frame.
    Drop,
}

/// Discord's session of the shard.
struct ServerSession {
    seq: u64,
    /// Sequence numbers and event IDs Discord still holds for a resume.
    buffer: VecDeque<(u64, u64)>,
    /// Lost in an outage: the next RESUME is refused.
    lost: bool,
}

/// Discord's view of the shard.
struct Discord {
    session: Option<ServerSession>,
    sessions: u32,
    next_event: Mono,
    /// The last event ID generated for this shard; IDs grow by one.
    last_id: u64,
    /// Answer the next IDENTIFY with INVALID_SESSION.
    reject_identify: bool,
}

/// One connection's frames in flight to the client.
#[derive(Default)]
struct Conn {
    pending: VecDeque<(Mono, Frame)>,
    /// Discord sends new events on this connection.
    delivering: bool,
    /// A zombie: Discord sends nothing and ignores what it receives.
    silent: bool,
}

impl Conn {
    /// Queues `frame` to arrive at `at`, never before a frame queued
    /// earlier (one TCP stream).
    fn push(&mut self, at: Mono, frame: Frame) {
        if self.silent {
            return;
        }
        let at = self.pending.back().map_or(at, |&(last, _)| at.max(last));
        self.pending.push_back((at, frame));
    }
}

enum Flow {
    Continue,
    End(Failure),
}

struct Shard {
    number: u32,
    shared: Shared,
    rng: fastrand::Rng,
    session: Session,
    governor: Governor,
    discord: Discord,
    /// The last event ID the bot processed.
    processed: u64,
    connected: bool,
    /// Hit by the current scenario and not connected again since.
    affected: bool,
    identify_requested: bool,
    text: String,
}

/// Runs shard `number` until it stops for good or the simulation ends.
pub(super) async fn run(
    number: u32,
    session: Session,
    shared: Shared,
    mut scenarios: watch::Receiver<u64>,
) {
    let seed = shared.world.borrow().seed;
    let interval = shared.timing.event_interval;
    // Spread the event times of the shards over one interval.
    let phase = interval.mul_f64(f64::from(number % 1000) / 1000.0);
    let mut shard = Shard {
        number,
        rng: fastrand::Rng::with_seed(super::world::splitmix(seed ^ u64::from(number))),
        session,
        governor: Governor::new(),
        discord: Discord {
            session: None,
            sessions: 0,
            next_event: shared.clock.mono().saturating_add(phase),
            last_id: 0,
            reject_identify: false,
        },
        processed: 0,
        connected: false,
        // The cold start: registered by the simulation before spawning.
        affected: true,
        identify_requested: false,
        text: String::with_capacity(128),
        shared,
    };
    loop {
        let failure = match shard.connection(&mut scenarios).await {
            Ok(failure) => failure,
            Err(reason) => return shard.stop(reason),
        };
        if shard.connected {
            shard.connected = false;
            shard.shared.world.borrow_mut().down();
        }
        let now = shard.shared.clock.mono();
        let can_resume = shard.session.on_close(failure);
        let plan = shard
            .governor
            .on_failure(failure, can_resume, now, shard.rng.f64());
        match plan.action {
            CloseAction::Identify => shard.session.forget(),
            CloseAction::Fatal(reason) => return shard.stop(format!("{reason:?}")),
            _ => {}
        }
        let until = now.saturating_add(plan.delay);
        loop {
            tokio::select! {
                biased;
                changed = scenarios.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    shard.on_scenario(&mut scenarios, None);
                }
                () = shard.shared.clock.sleep_until(until) => break,
            }
        }
    }
}

impl Shard {
    fn now(&self) -> Mono {
        self.shared.clock.mono()
    }

    fn stop(&mut self, reason: String) {
        let now = self.now();
        let affected = std::mem::take(&mut self.affected);
        self.shared
            .world
            .borrow_mut()
            .stop(self.number, reason, now, affected);
    }

    /// One connection, from connecting to its end.
    async fn connection(
        &mut self,
        scenarios: &mut watch::Receiver<u64>,
    ) -> Result<Failure, String> {
        let latency = self.shared.timing.latency;
        // Connecting (TCP, TLS, upgrade) takes a round trip.
        let opened = self.now().saturating_add(latency * 2);
        self.shared.clock.sleep_until(opened).await;
        let now = self.now();
        if self.shared.world.borrow().outage(now) {
            return Ok(Failure::Connect);
        }
        self.session.on_open(now);
        let mut conn = Conn::default();
        conn.push(now.saturating_add(latency), Frame::Hello);
        self.identify_requested = false;
        let queue = Arc::clone(&self.shared.queue);
        let mut acquire = None;
        let ended = loop {
            if let Some(failure) = self.pump(&mut conn) {
                break Ok(failure);
            }
            if std::mem::take(&mut self.identify_requested) && acquire.is_none() {
                self.shared.world.borrow_mut().identify_waiting += 1;
                acquire = Some(queue.acquire(IdentifyRequest::new(
                    self.number,
                    self.shared.max_concurrency,
                )));
            }
            let wake = [
                self.session.next_wake(),
                conn.pending.front().map(|&(at, _)| at),
                Some(self.discord.next_event),
            ]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(now);
            tokio::select! {
                biased;
                granted = async { acquire.as_mut().expect("guarded").await }, if acquire.is_some() => {
                    acquire = None;
                    if let Err(failure) = self.granted(granted.is_ok(), &mut conn) {
                        break failure;
                    }
                }
                changed = scenarios.changed() => {
                    if changed.is_err() {
                        break Err("the simulation ended".to_owned());
                    }
                    self.on_scenario(scenarios, Some(&mut conn));
                }
                () = self.shared.clock.sleep_until(wake) => {}
            }
        };
        if acquire.is_some() {
            self.shared.world.borrow_mut().identify_waiting -= 1;
        }
        ended
    }

    /// The identify queue let the shard through: take a session start and
    /// send IDENTIFY.
    fn granted(&mut self, ok: bool, conn: &mut Conn) -> Result<(), Result<Failure, String>> {
        let now = self.now();
        let mass = {
            let mut world = self.shared.world.borrow_mut();
            let mass = world.identify_waiting > 1;
            world.identify_waiting -= 1;
            mass
        };
        if !ok {
            return Err(Ok(Failure::Connect));
        }
        if let Err(refused) = self.shared.world.borrow_mut().take_start(now, mass) {
            return Err(Err(format!("SessionStartsExhausted({refused:?})")));
        }
        if let Some(payload) = self.session.identify(now)
            && let Flow::End(failure) = self.on_step(Step::Send(payload), now, conn)
        {
            return Err(Ok(failure));
        }
        Ok(())
    }

    /// Delivers the frames that are due and runs the session's timers.
    fn pump(&mut self, conn: &mut Conn) -> Option<Failure> {
        let now = self.now();
        self.generate(now, Some(conn));
        while let Some(&(at, frame)) = conn.pending.front()
            && at <= now
        {
            conn.pending.pop_front();
            if let Flow::End(failure) = self.on_frame(frame, now, conn) {
                return Some(failure);
            }
        }
        loop {
            match self.session.poll(now) {
                Step::None => return None,
                step => {
                    if let Flow::End(failure) = self.on_step(step, now, conn) {
                        return Some(failure);
                    }
                }
            }
        }
    }

    /// Lets Discord generate the events due by `now` into its session.
    fn generate(&mut self, now: Mono, mut conn: Option<&mut Conn>) {
        let timing = self.shared.timing;
        while self.discord.next_event <= now {
            let at = self.discord.next_event;
            self.discord.next_event = at.saturating_add(timing.event_interval);
            let Some(session) = &mut self.discord.session else {
                continue;
            };
            session.seq += 1;
            self.discord.last_id += 1;
            session
                .buffer
                .push_back((session.seq, self.discord.last_id));
            let mut world = self.shared.world.borrow_mut();
            world.counters.generated += 1;
            world.counters.max_buffer = world.counters.max_buffer.max(session.buffer.len());
            if let Some(conn) = conn.as_deref_mut()
                && conn.delivering
            {
                let frame = Frame::Event {
                    seq: session.seq,
                    id: self.discord.last_id,
                };
                conn.push(at.saturating_add(timing.latency), frame);
            }
        }
    }

    fn on_frame(&mut self, frame: Frame, now: Mono, conn: &mut Conn) -> Flow {
        if let Frame::Drop = frame {
            return Flow::End(Failure::Closed(None));
        }
        self.encode(frame);
        let Ok(envelope) = peek(self.text.as_bytes()) else {
            return Flow::End(Failure::Decompress);
        };
        let before = self.session.phase();
        let jitter = self.rng.f64();
        let Ok(step) = self
            .session
            .on_frame(self.text.as_bytes(), &envelope, now, jitter)
        else {
            return Flow::End(Failure::Decompress);
        };
        if before != Phase::Connected && self.session.phase() == Phase::Connected {
            self.governor.on_up(now);
            self.connected = true;
            let affected = std::mem::take(&mut self.affected);
            self.shared.world.borrow_mut().up(now, affected);
        }
        if let (Step::Dispatch, Frame::Event { id, .. }) = (&step, frame) {
            self.process(id);
        }
        self.on_step(step, now, conn)
    }

    /// The bot's handler ran for event `id`.
    fn process(&mut self, id: u64) {
        let mut world = self.shared.world.borrow_mut();
        if id <= self.processed {
            world.counters.duplicates += 1;
            return;
        }
        world.counters.gaps += id - self.processed - 1;
        world.counters.processed += 1;
        self.processed = id;
    }

    fn on_step(&mut self, step: Step, now: Mono, conn: &mut Conn) -> Flow {
        match step {
            Step::Identify => self.identify_requested = true,
            Step::Send(payload) => self.receive(&payload, now, conn),
            Step::Reconnect { code, failure, .. } => {
                // Closing with 1000 ends the session on Discord's side.
                if code == 1000 {
                    self.discord.session = None;
                }
                return Flow::End(failure);
            }
            _ => {}
        }
        Flow::Continue
    }

    /// Discord receives `payload` from the shard.
    fn receive(&mut self, payload: &[u8], now: Mono, conn: &mut Conn) {
        if conn.silent {
            return;
        }
        let Ok(envelope) = peek(payload) else {
            return;
        };
        let answer = now.saturating_add(self.shared.timing.latency * 2);
        let data = envelope.data(payload).unwrap_or_default();
        match envelope.op {
            1 => {
                conn.push(answer, Frame::Ack);
                // Discord no longer needs what the bot confirmed, except a
                // few events it replays again on purpose.
                let keep = self.shared.timing.replay_duplicates;
                if let (Some(session), Some(seq)) = (&mut self.discord.session, parse_u64(data)) {
                    while session
                        .buffer
                        .front()
                        .is_some_and(|&(s, _)| s + keep <= seq)
                    {
                        session.buffer.pop_front();
                    }
                }
            }
            2 => self.on_identify(now, answer, conn),
            6 => self.on_resume(data, answer, conn),
            _ => {}
        }
    }

    fn on_identify(&mut self, now: Mono, answer: Mono, conn: &mut Conn) {
        self.shared.world.borrow_mut().identified(self.number, now);
        if std::mem::take(&mut self.discord.reject_identify) {
            conn.push(answer, Frame::Invalid);
            return;
        }
        // Events of an earlier session that never reached the bot are gone.
        let lost = self.discord.last_id - self.processed;
        self.shared.world.borrow_mut().counters.lost += lost;
        self.processed = self.discord.last_id;
        self.discord.sessions += 1;
        self.discord.session = Some(ServerSession {
            seq: 1,
            buffer: VecDeque::new(),
            lost: false,
        });
        conn.push(
            answer,
            Frame::Ready {
                session: self.discord.sessions,
            },
        );
        conn.delivering = true;
    }

    fn on_resume(&mut self, data: &[u8], answer: Mono, conn: &mut Conn) {
        self.shared.world.borrow_mut().counters.resumes += 1;
        if self.discord.session.as_ref().is_some_and(|s| s.lost) {
            self.discord.session = None;
        }
        let Some(session) = &self.discord.session else {
            conn.push(answer, Frame::Invalid);
            return;
        };
        let from = resume_seq(data).saturating_sub(self.shared.timing.replay_duplicates);
        for &(seq, id) in session.buffer.iter().filter(|&&(seq, _)| seq > from) {
            conn.push(answer, Frame::Event { seq, id });
        }
        conn.push(answer, Frame::Resumed);
        conn.delivering = true;
    }

    /// Applies the scenario that just started to this shard.
    fn on_scenario(&mut self, scenarios: &mut watch::Receiver<u64>, conn: Option<&mut Conn>) {
        let epoch = *scenarios.borrow_and_update();
        let Some(active) = self.shared.world.borrow().active else {
            return;
        };
        if active.epoch != epoch {
            return;
        }
        let now = self.now();
        let latency = self.shared.timing.latency;
        let world = Rc::clone(&self.shared.world);
        let number = self.number;
        let picks = move |salt, per_mille| world.borrow().picks(epoch, number, salt, per_mille);
        let identifies = match active.scenario {
            Scenario::ColdStart => return,
            Scenario::ReconnectStorm => {
                let Some(conn) = conn else { return };
                conn.push(now.saturating_add(latency), Frame::Reconnect);
                0
            }
            Scenario::Zombies { per_mille } => {
                let (Some(conn), true) = (conn, picks(1, per_mille)) else {
                    return;
                };
                conn.pending.clear();
                conn.silent = true;
                self.shared.world.borrow_mut().counters.zombies += 1;
                0
            }
            Scenario::InvalidSessions {
                per_mille,
                rejected_per_mille,
            } => {
                if !picks(2, per_mille) {
                    return;
                }
                self.discord.session = None;
                self.discord.reject_identify = picks(3, rejected_per_mille);
                if let Some(conn) = conn {
                    conn.push(now.saturating_add(latency), Frame::Invalid);
                }
                1 + u32::from(self.discord.reject_identify)
            }
            Scenario::Outage { lost_per_mille, .. } => {
                // Events Discord generates during the outage belong to the
                // session until the failed resume discards it.
                self.generate(now, None);
                let lost = picks(4, lost_per_mille);
                if let (Some(session), true) = (&mut self.discord.session, lost) {
                    session.lost = true;
                }
                if let Some(conn) = conn {
                    conn.pending.clear();
                    conn.push(now, Frame::Drop);
                }
                u32::from(lost)
            }
        };
        self.affected = true;
        self.shared.world.borrow_mut().hit(self.number, identifies);
    }

    /// Writes `frame` as gateway JSON into the scratch buffer.
    fn encode(&mut self, frame: Frame) {
        let text = &mut self.text;
        text.clear();
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Payload Structure": op, d, s and t.
        let _ = match frame {
            Frame::Hello => write!(
                text,
                r#"{{"op":10,"s":null,"t":null,"d":{{"heartbeat_interval":{}}}}}"#,
                self.shared.timing.heartbeat_interval.as_millis()
            ),
            Frame::Ready { session } => write!(
                text,
                r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"s{}-{session}","resume_gateway_url":"wss://resume.sim.invalid"}}}}"#,
                self.number
            ),
            Frame::Resumed => write!(text, r#"{{"op":0,"s":null,"t":"RESUMED","d":{{}}}}"#),
            Frame::Event { seq, id } => write!(
                text,
                r#"{{"op":0,"s":{seq},"t":"MESSAGE_CREATE","d":{{"id":"{id}"}}}}"#
            ),
            Frame::Ack => write!(text, r#"{{"op":11,"s":null,"t":null,"d":null}}"#),
            Frame::Reconnect => write!(text, r#"{{"op":7,"s":null,"t":null,"d":null}}"#),
            Frame::Invalid => write!(text, r#"{{"op":9,"s":null,"t":null,"d":false}}"#),
            Frame::Drop => Ok(()),
        };
    }
}

fn parse_u64(text: &[u8]) -> Option<u64> {
    std::str::from_utf8(text).ok()?.trim().parse().ok()
}

/// The `seq` of a RESUME payload's `d`.
fn resume_seq(data: &[u8]) -> u64 {
    serde_json::from_slice::<serde_json::Value>(data)
        .ok()
        .and_then(|d| d.get("seq").and_then(serde_json::Value::as_u64))
        .unwrap_or(0)
}
