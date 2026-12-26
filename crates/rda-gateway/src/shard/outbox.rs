//! The commands waiting to go out on a shard's connection.
//!
//! Commands from [`ShardHandle`](super::control::ShardHandle)s wait here
//! until the connection's outgoing limit lets them through, in the order
//! they came. The presence is not queued: it is a single slot, where a
//! newer presence replaces one not yet sent, and it is paced on its own so
//! a bot that changes its presence in a loop cannot use up the window.
//!
//! Voice states that nobody waits for stay queued while the shard has no
//! session, so a join or leave during a short outage is not lost.

use std::collections::VecDeque;
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Mono;
use rda_model::id::GuildId;
use tokio::sync::oneshot;

use super::command::VoiceStateRequest;
use super::outbound::GatewayCommandError;
use super::session::Session;

/// How many commands may wait; more are refused with
/// [`GatewayCommandError::QueueFull`].
pub(crate) const QUEUE_CAP: usize = 128;

/// One presence update per this interval on average.
const PRESENCE_INTERVAL: Duration = Duration::from_secs(15);

/// How many presence updates may go out back to back.
const PRESENCE_BURST: u32 = 5;

/// Where a queued command's outcome goes.
pub(crate) type Reply = oneshot::Sender<Result<(), GatewayCommandError>>;

/// What the shard task does next with the outbox.
#[derive(Debug)]
pub(crate) enum Next {
    /// Write `payload` now (its slot is taken) and report the outcome to
    /// `reply`, if any.
    Send {
        payload: Bytes,
        reply: Option<Reply>,
        /// What to put back if the write fails.
        kept: Kept,
    },
    /// Nothing can go before this time.
    WaitUntil(Mono),
    /// Nothing waits, or the session is not connected.
    Idle,
}

/// What of a payload that could not be written waits for the next
/// connection; see [`Outbox::put_back`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    /// Nothing: its sender is told that it did not go out.
    No,
    /// The presence.
    Presence,
    /// The voice state of a guild, and whether it is a leave.
    Voice(GuildId, bool),
}

/// A command waiting for its turn.
#[derive(Debug)]
struct Queued {
    payload: Bytes,
    reply: Reply,
    /// The guild of a voice state to keep across connections, and whether
    /// it is a leave.
    voice: Option<(GuildId, bool)>,
}

/// The commands waiting on one shard. It outlives connections: the
/// presence slot and its pacing are per shard and queued voice states wait
/// for the next session; other queued commands are failed when a
/// connection ends.
#[derive(Debug, Default)]
pub(crate) struct Outbox {
    queue: VecDeque<Queued>,
    presence: Option<Bytes>,
    /// The presence pacing's theoretical arrival time (a GCRA); `None`
    /// before the first presence update.
    presence_tat: Option<Mono>,
}

impl Outbox {
    /// Queues a command, or refuses it when the queue is full.
    pub(crate) fn push(&mut self, payload: Bytes, reply: Reply) {
        self.enqueue(Queued {
            payload,
            reply,
            voice: None,
        });
    }

    /// Queues a voice state that waits for a session, in place of the
    /// guild's older ones. A join keeps a leave before it: a session that
    /// resumes may still have the bot in that channel, and the join alone
    /// would then change nothing and bring no new voice server.
    pub(crate) fn push_voice(&mut self, state: &VoiceStateRequest, payload: Bytes, reply: Reply) {
        let guild = state.guild_id;
        let leaves = state.channel_id.is_none();
        self.queue
            .retain(|queued| !matches!(queued.voice, Some((of, leave)) if of == guild && (leaves || !leave)));
        self.enqueue(Queued {
            payload,
            reply,
            voice: Some((guild, leaves)),
        });
    }

    fn enqueue(&mut self, queued: Queued) {
        // Voice states kept from an outage do not count: they are bounded
        // by the shard's guilds, and must not keep other commands out.
        let kept = |queued: &Queued| queued.voice.is_some();
        if !kept(&queued) && self.queue.iter().filter(|other| !kept(other)).count() >= QUEUE_CAP {
            let _ = queued.reply.send(Err(GatewayCommandError::QueueFull));
        } else {
            self.queue.push_back(queued);
        }
    }

    /// How many commands wait, the presence included.
    pub(crate) fn len(&self) -> usize {
        self.queue.len() + usize::from(self.presence.is_some())
    }

    /// Puts a presence update in the slot, replacing one not yet sent.
    pub(crate) fn set_presence(&mut self, payload: Bytes) {
        self.presence = Some(payload);
    }

    /// Empties the presence slot, for when IDENTIFY carried the presence.
    pub(crate) fn clear_presence(&mut self) {
        self.presence = None;
    }

    /// Takes back a payload whose write failed, so the next connection
    /// sends it: a presence unless a newer one waits, a voice state in
    /// front of the others (only a join can wait behind a leave of the same
    /// guild, and it belongs there). A voice state's `reply` is answered
    /// when it goes out; any other command is told that it did not.
    pub(crate) fn put_back(&mut self, payload: Bytes, reply: Option<Reply>, kept: Kept) {
        match (kept, reply) {
            (Kept::Presence, _) => {
                self.presence.get_or_insert(payload);
            }
            (Kept::Voice(guild, leaves), Some(reply)) => self.queue.push_front(Queued {
                payload,
                reply,
                voice: Some((guild, leaves)),
            }),
            (_, Some(reply)) => {
                let _ = reply.send(Err(GatewayCommandError::SessionInactive));
            }
            (_, None) => {}
        }
    }

    /// Fails the queued commands, for when the connection ended. The
    /// presence slot and the voice states are kept for the next
    /// connection.
    pub(crate) fn fail_queued(&mut self) {
        for queued in std::mem::take(&mut self.queue) {
            if queued.voice.is_some() {
                self.queue.push_back(queued);
            } else {
                let _ = queued.reply.send(Err(GatewayCommandError::SessionInactive));
            }
        }
    }

    /// What to do at `now`: send the presence or the oldest command when
    /// the limits allow, or wait.
    pub(crate) fn next(&mut self, now: Mono, session: &mut Session) -> Next {
        let mut wait: Option<Mono> = None;
        if self.presence.is_some() {
            let allowed_at = self.presence_allowed_at(now);
            if allowed_at <= now {
                match session.acquire_user(now) {
                    Ok(()) => {
                        let tat = self.presence_tat.map_or(now, |tat| tat.max(now));
                        self.presence_tat = Some(tat.saturating_add(PRESENCE_INTERVAL));
                        return Next::Send {
                            payload: self.presence.take().unwrap_or_default(),
                            reply: None,
                            kept: Kept::Presence,
                        };
                    }
                    Err(GatewayCommandError::RateLimited { retry_at }) => {
                        return Next::WaitUntil(retry_at);
                    }
                    Err(_) => return Next::Idle,
                }
            }
            wait = Some(allowed_at);
        }
        if !self.queue.is_empty() {
            match session.acquire_user(now) {
                Ok(()) => {
                    if let Some(queued) = self.queue.pop_front() {
                        return Next::Send {
                            payload: queued.payload,
                            reply: Some(queued.reply),
                            kept: queued
                                .voice
                                .map_or(Kept::No, |(guild, leaves)| Kept::Voice(guild, leaves)),
                        };
                    }
                }
                Err(GatewayCommandError::RateLimited { retry_at }) => {
                    wait = Some(wait.map_or(retry_at, |at| at.min(retry_at)));
                }
                Err(_) => return Next::Idle,
            }
        }
        wait.map_or(Next::Idle, Next::WaitUntil)
    }

    /// When the presence pacing lets the next update through.
    fn presence_allowed_at(&self, now: Mono) -> Mono {
        let tolerance = PRESENCE_INTERVAL.saturating_mul(PRESENCE_BURST - 1);
        match self.presence_tat {
            Some(tat) => tat.checked_sub(tolerance).unwrap_or(Mono::ZERO).max(now),
            None => now,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::command::voice_state_payload;
    use super::*;
    use crate::shard::peek::peek;
    use crate::shard::session::{SessionConfig, ShardId};
    use rda_model::gateway::Intents;
    use rda_model::secret::Token;

    fn at(ms: u64) -> Mono {
        Mono::from_nanos(ms * 1_000_000)
    }

    fn feed(session: &mut Session, frame: &str, now: Mono) {
        let envelope = peek(frame.as_bytes()).unwrap();
        session
            .on_frame(frame.as_bytes(), &envelope, now, 0.0)
            .unwrap();
    }

    /// A session that is connected, with a 41.25 s heartbeat interval.
    fn connected() -> Session {
        let token = Token::new("abc.def").unwrap();
        let shard = ShardId::SINGLE;
        let mut session = Session::new(SessionConfig::new(token, shard, Intents::GUILDS));
        session.on_open(at(0));
        feed(
            &mut session,
            r#"{"op":10,"d":{"heartbeat_interval":41250}}"#,
            at(0),
        );
        session.identify(at(0)).unwrap();
        feed(
            &mut session,
            r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"s","resume_gateway_url":"wss://r"}}"#,
            at(0),
        );
        session
    }

    fn sent(next: Next) -> (Bytes, Option<Reply>) {
        match next {
            Next::Send { payload, reply, .. } => (payload, reply),
            other => panic!("expected a send, got {other:?}"),
        }
    }

    #[test]
    fn commands_wait_for_a_connected_session_and_go_in_order() {
        let mut outbox = Outbox::default();
        let mut session = Session::new(SessionConfig::new(
            Token::new("abc.def").unwrap(),
            ShardId::SINGLE,
            Intents::GUILDS,
        ));
        let (reply, mut first) = oneshot::channel();
        outbox.push(Bytes::from_static(b"one"), reply);
        let (reply, _second) = oneshot::channel();
        outbox.push(Bytes::from_static(b"two"), reply);
        assert!(matches!(outbox.next(at(0), &mut session), Next::Idle));

        let mut session = connected();
        let (payload, reply) = sent(outbox.next(at(1), &mut session));
        assert_eq!(&payload[..], b"one");
        reply.unwrap().send(Ok(())).unwrap();
        assert_eq!(first.try_recv().unwrap(), Ok(()));
        outbox.fail_queued();
        assert!(matches!(outbox.next(at(2), &mut session), Next::Idle));
    }

    #[test]
    fn voice_states_wait_for_the_next_session_and_replace_older_ones() {
        let guild = |id| GuildId::new(id).unwrap();
        let channel = |id| rda_model::id::ChannelId::new(id).unwrap();
        let mut outbox = Outbox::default();
        let queue = |outbox: &mut Outbox, state: VoiceStateRequest| {
            let payload = voice_state_payload(&state).unwrap();
            outbox.push_voice(&state, payload.clone(), oneshot::channel().0);
            payload
        };
        queue(&mut outbox, VoiceStateRequest::join(guild(1), channel(5)));
        let other = queue(&mut outbox, VoiceStateRequest::join(guild(2), channel(6)));
        let leave = queue(&mut outbox, VoiceStateRequest::leave(guild(1)));
        queue(&mut outbox, VoiceStateRequest::join(guild(1), channel(7)));
        let join = queue(&mut outbox, VoiceStateRequest::join(guild(1), channel(8)));
        let (reply, mut command) = oneshot::channel();
        outbox.push(Bytes::from_static(b"members"), reply);

        outbox.fail_queued();
        assert_eq!(
            command.try_recv().unwrap(),
            Err(GatewayCommandError::SessionInactive)
        );
        let mut session = connected();
        for expected in [other, leave, join] {
            assert_eq!(sent(outbox.next(at(1), &mut session)).0, expected);
        }
        assert!(matches!(outbox.next(at(1), &mut session), Next::Idle));
    }

    #[test]
    fn a_full_queue_refuses_commands() {
        let mut outbox = Outbox::default();
        let mut receivers = Vec::new();
        for _ in 0..QUEUE_CAP {
            let (reply, receiver) = oneshot::channel();
            outbox.push(Bytes::new(), reply);
            receivers.push(receiver);
        }
        let (reply, mut refused) = oneshot::channel();
        outbox.push(Bytes::new(), reply);
        assert_eq!(
            refused.try_recv().unwrap(),
            Err(GatewayCommandError::QueueFull)
        );
        outbox.fail_queued();
        assert_eq!(
            receivers[0].try_recv().unwrap(),
            Err(GatewayCommandError::SessionInactive)
        );
    }

    #[test]
    fn commands_beyond_the_user_share_wait_for_the_window() {
        let mut outbox = Outbox::default();
        let mut session = connected();
        let mut receivers = Vec::new();
        // 120 - 3 heartbeats - 1 identify - 2 margin = 114, and IDENTIFY
        // already took one slot of the window, which counts too.
        for _ in 0..114 {
            let (reply, receiver) = oneshot::channel();
            outbox.push(Bytes::new(), reply);
            receivers.push(receiver);
        }
        let mut sends = 0;
        loop {
            match outbox.next(at(10), &mut session) {
                Next::Send { .. } => sends += 1,
                Next::WaitUntil(retry_at) => {
                    assert_eq!(retry_at, at(60_000), "when IDENTIFY's slot frees up");
                    break;
                }
                Next::Idle => panic!("commands are waiting"),
            }
        }
        assert_eq!(sends, 113);
        assert!(matches!(
            outbox.next(at(60_000), &mut session),
            Next::Send { .. }
        ));
    }

    #[test]
    fn the_presence_is_a_paced_last_writer_wins_slot() {
        let mut outbox = Outbox::default();
        let mut session = connected();
        for second in 0..5 {
            outbox.set_presence(Bytes::from(format!("p{second}")));
            let (payload, reply) = sent(outbox.next(at(second * 1000), &mut session));
            assert_eq!(payload, Bytes::from(format!("p{second}")));
            assert!(reply.is_none());
        }
        // The burst of five is used up: the next goes 15 s after the first.
        outbox.set_presence(Bytes::from_static(b"old"));
        outbox.set_presence(Bytes::from_static(b"new"));
        assert!(matches!(
            outbox.next(at(5_000), &mut session),
            Next::WaitUntil(when) if when == at(15_000)
        ));
        let (payload, _) = sent(outbox.next(at(15_000), &mut session));
        assert_eq!(
            &payload[..],
            b"new",
            "the newer presence replaced the older"
        );
        assert!(matches!(outbox.next(at(15_001), &mut session), Next::Idle));

        outbox.set_presence(Bytes::from_static(b"carried"));
        outbox.clear_presence();
        assert!(matches!(outbox.next(at(90_000), &mut session), Next::Idle));
    }

    #[test]
    fn what_a_failed_write_carried_goes_out_on_the_next_connection() {
        let guild = GuildId::new(1).unwrap();
        let join = VoiceStateRequest::join(guild, rda_model::id::ChannelId::new(5).unwrap());
        let payload = voice_state_payload(&join).unwrap();
        let mut outbox = Outbox::default();
        let mut session = connected();
        let fail = |outbox: &mut Outbox, session: &mut Session| match outbox.next(at(1), session) {
            Next::Send {
                payload,
                reply,
                kept,
            } => outbox.put_back(payload, reply, kept),
            other => panic!("expected a send, got {other:?}"),
        };
        outbox.set_presence(Bytes::from_static(b"presence"));
        fail(&mut outbox, &mut session);
        let mut session = connected();
        assert_eq!(&sent(outbox.next(at(1), &mut session)).0[..], b"presence");

        let (reply, mut joined) = oneshot::channel();
        outbox.push_voice(&join, payload.clone(), reply);
        let leave = VoiceStateRequest::leave(GuildId::new(2).unwrap());
        outbox.push_voice(
            &leave,
            voice_state_payload(&leave).unwrap(),
            oneshot::channel().0,
        );
        fail(&mut outbox, &mut session);
        outbox.fail_queued();
        assert!(joined.try_recv().is_err(), "not answered yet");
        let mut session = connected();
        let (sent_payload, reply) = sent(outbox.next(at(1), &mut session));
        assert_eq!(sent_payload, payload, "in front, as before");
        reply.unwrap().send(Ok(())).unwrap();
        sent(outbox.next(at(1), &mut session));

        let (reply, mut command) = oneshot::channel();
        outbox.push(Bytes::from_static(b"members"), reply);
        fail(&mut outbox, &mut session);
        assert_eq!(
            command.try_recv().unwrap(),
            Err(GatewayCommandError::SessionInactive)
        );
        assert!(matches!(outbox.next(at(1), &mut session), Next::Idle));
    }
}
