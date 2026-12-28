//! Forwards the bot's voice events to a voice backend, and lets the backend
//! send the bot's voice state.
//!
//! A voice backend (such as the Lavalink client of the `lavalink` feature,
//! or [`Voice`] of the `voice` feature) implements [`VoiceConnector`]; add
//! it with
//! [`ClientBuilder::voice_connector`](crate::client::ClientBuilder::voice_connector)
//! (or [`ClientBuilder::lavalink`], [`ClientBuilder::voice`]).
//! While the client runs:
//!
//! - the backend gets a [`VoiceShardSender`] that sends opcode 4 on the
//!   guild's shard, through [`VoiceConnector::attach`];
//! - the bot's own `VOICE_STATE_UPDATE`s and every `VOICE_SERVER_UPDATE`
//!   reach it as soon as the shard parsed them, before any handler queue,
//!   so joining a channel in a busy guild does not wait behind other
//!   events (the events still reach handlers as usual);
//! - it hears when a shard starts a new session (`READY`, which ends the
//!   voice connections of the old one), loses its connection, resumes, or
//!   stops for good, and when a new generation of shards took over.
//!
#![cfg_attr(
    feature = "lavalink",
    doc = "[`ClientBuilder::lavalink`]: crate::client::ClientBuilder::lavalink"
)]
#![cfg_attr(
    not(feature = "lavalink"),
    doc = "[`ClientBuilder::lavalink`]: crate#feature-flags"
)]
#![cfg_attr(
    feature = "voice",
    doc = "[`ClientBuilder::voice`]: crate::client::ClientBuilder::voice"
)]
#![cfg_attr(
    not(feature = "voice"),
    doc = "[`ClientBuilder::voice`]: crate#feature-flags"
)]
#![cfg_attr(not(feature = "voice"), doc = "[`Voice`]: crate#feature-flags")]
//!
//! With the feature `voice`, this module also holds RDA's own voice client
//! (the `rda-voice` crate): [`Voice`], `Call`, tracks, inputs and, with
//! `voice-receive`, receiving audio.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::time::Mono;
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
use rda_gateway::shard::control::ShardHandle;
use rda_model::gateway::DispatchEvent;
use rda_model::id::{GuildId, UserId};

pub use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceSendError, VoiceShardSender, VoiceStateRequest,
};
/// RDA's voice client (feature `voice`): see the `rda-voice` crate.
#[cfg(feature = "voice")]
pub use rda_voice::*;

/// The running shards' handles, by shard number; empty while the client
/// is not running.
pub(crate) type ShardHandles = Arc<dyn Fn() -> Vec<ShardHandle> + Send + Sync>;

/// Sends voice states on the client's shards.
pub(crate) struct ShardVoiceSender {
    pub(crate) shards: ShardHandles,
}

impl VoiceShardSender for ShardVoiceSender {
    fn update_voice_state(&self, state: VoiceStateRequest) -> Result<(), VoiceSendError> {
        let guild = state.guild_id;
        let shards = (self.shards)();
        let total = NonZeroU32::new(u32::try_from(shards.len()).unwrap_or(u32::MAX))
            .ok_or(VoiceSendError::NotRunning)?;
        let shard = usize::try_from(guild.shard_id(total)).unwrap_or(usize::MAX);
        let handle = shards.get(shard).ok_or(VoiceSendError::no_shard(guild))?;
        handle
            .queue_voice_state(&state)
            .map_err(|error| VoiceSendError::Refused(error.to_string()))
    }

    fn shard_of(&self, guild: GuildId) -> Option<u32> {
        let total = NonZeroU32::new(u32::try_from((self.shards)().len()).ok()?)?;
        Some(guild.shard_id(total))
    }
}

/// The voice backend and what it was told, shared by every generation of
/// shards.
pub(crate) struct Backend {
    connector: Arc<dyn VoiceConnector>,
    /// The bot's user ID, from the first `READY`.
    user: Mutex<Option<UserId>>,
    /// The shards whose new session [`resharded`](Self::resharded) told, and
    /// when. Their `READY` may still be on its way to the handlers.
    told: Mutex<HashMap<u32, Mono>>,
}

impl Backend {
    pub(crate) fn new(connector: Arc<dyn VoiceConnector>) -> Self {
        Self {
            connector,
            user: Mutex::new(None),
            told: Mutex::default(),
        }
    }

    fn user(&self) -> Option<UserId> {
        *self.user.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The shard has no session until it says otherwise.
    fn offline(&self, shard: u32) {
        self.connector
            .on_shard_session(shard, ShardSessionChange::Offline);
    }

    /// The shards of `served` stopped for good.
    pub(crate) fn closed(&self, served: std::ops::Range<u32>) {
        for shard in served {
            self.connector
                .on_shard_session(shard, ShardSessionChange::Closed);
        }
    }

    /// A new generation of `total` shards took over, of which this process
    /// runs `served`. Their `READY`s came before and were not told: the voice
    /// states of the bot belong to sessions that end now, so every call has
    /// to join again.
    pub(crate) fn resharded(
        &self,
        served: &std::ops::Range<u32>,
        total: u32,
        connected: impl Fn(u32) -> bool,
        now: Mono,
    ) {
        let user = self.user();
        let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        told.clear();
        for shard in 0..total {
            if !served.contains(&shard) {
                self.closed(shard..shard + 1);
                continue;
            }
            if let Some(user) = user {
                self.connector
                    .on_shard_session(shard, ShardSessionChange::reidentified(user));
            }
            if !connected(shard) {
                self.offline(shard);
            } else if user.is_some() {
                told.insert(shard, now);
            }
        }
    }

    /// Whether `resharded` told the session of `shard` whose `READY` arrived
    /// at `received_at`.
    fn has_told(&self, shard: u32, received_at: Mono) -> bool {
        let told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
        told.get(&shard).is_some_and(|at| received_at <= *at)
    }
}

/// Hands voice events to the connector before passing every event on.
///
/// Only the serving generation of shards is heard. The connector finds the
/// calls of a shard with the shard count of that generation, and the bot's
/// voice states belong to its sessions.
///
/// Each event reaches the connector once. A shard offers an event the
/// dispatcher refused (it was full) again and again until it is taken;
/// those repeats are not observed again, since the connector acts on
/// every voice event it hears (a `READY` makes every call rejoin, a
/// `VOICE_SERVER_UPDATE` starts a new voice connection).
pub(crate) struct Observed {
    backend: Arc<Backend>,
    inner: Arc<dyn Dispatch>,
    /// The generation the events come from, and the one that serves; `None`
    /// for events of an external source.
    generation: Option<(u64, Arc<AtomicU64>)>,
    /// Per shard, the envelope the inner dispatcher refused last, by its
    /// sequence number and receive time: it was observed already.
    refused: Mutex<HashMap<u32, EnvelopeKey>>,
}

/// Tells an envelope offered again apart from the next one of its shard:
/// a shard offers its envelopes strictly in order, and repeats a refused
/// one until it is taken.
type EnvelopeKey = (Option<u64>, Mono);

impl Observed {
    pub(crate) fn new(
        backend: Arc<Backend>,
        inner: Arc<dyn Dispatch>,
        generation: Option<(u64, Arc<AtomicU64>)>,
    ) -> Self {
        Self {
            backend,
            inner,
            generation,
            refused: Mutex::default(),
        }
    }

    fn serves(&self) -> bool {
        self.generation
            .as_ref()
            .is_none_or(|(generation, serving)| serving.load(Ordering::Acquire) == *generation)
    }

    fn observe(&self, envelope: &Envelope) {
        let connector = &self.backend.connector;
        if let Payload::Event(DispatchEvent::Ready(ready)) = &envelope.payload {
            // The same in every generation.
            *(self.backend.user.lock()).unwrap_or_else(PoisonError::into_inner) =
                Some(ready.user.id);
        }
        if !self.serves() {
            return;
        }
        match &envelope.payload {
            // The shard that completes a generation: the calls joined again
            // when it took over, and once is enough.
            Payload::Event(DispatchEvent::Ready(_))
                if self.backend.has_told(envelope.shard, envelope.received_at) => {}
            Payload::Event(DispatchEvent::Ready(ready)) => {
                let user_id = ready.user.id;
                connector
                    .on_shard_session(envelope.shard, ShardSessionChange::reidentified(user_id));
            }
            Payload::Event(DispatchEvent::Resumed) => {
                connector.on_shard_session(envelope.shard, ShardSessionChange::Resumed);
            }
            Payload::Event(DispatchEvent::VoiceStateUpdate(state)) => {
                if self.backend.user() == Some(state.user_id) {
                    connector.on_voice_state(state);
                }
            }
            Payload::Event(DispatchEvent::VoiceServerUpdate(server)) => {
                connector.on_voice_server(server);
            }
            // discord: opcodes-and-status-codes.mdx, "Gateway Close Event
            // Codes": 4011, sharding required. More shards replace this one;
            // when they cannot, the client stops and says so (`closed`).
            Payload::Lifecycle(
                Lifecycle::Disconnected {
                    will_reconnect: true,
                    ..
                }
                | Lifecycle::Disconnected {
                    code: Some(4011), ..
                },
            ) => self.backend.offline(envelope.shard),
            Payload::Lifecycle(Lifecycle::Disconnected { .. }) => {
                connector.on_shard_session(envelope.shard, ShardSessionChange::Closed);
            }
            _ => {}
        }
    }
}

impl Dispatch for Observed {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        let shard = envelope.shard;
        let key = (envelope.seq, envelope.received_at);
        let repeat = self
            .refused
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&shard)
            .is_some_and(|refused| refused == key);
        if !repeat {
            self.observe(&envelope);
        }
        let result = self.inner.try_dispatch(envelope);
        if result.is_err() {
            self.refused
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(shard, key);
        }
        result
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

#[cfg(test)]
mod tests {
    use rda_model::id::ChannelId;

    use std::sync::Mutex;

    use rda_gateway::shard::control;
    use rda_model::gateway::{EventKind, VoiceServerUpdate};
    use rda_model::voice::VoiceState;

    use super::*;

    #[derive(Default)]
    struct Recorder {
        seen: Mutex<Vec<String>>,
    }

    impl VoiceConnector for Recorder {
        fn on_voice_state(&self, state: &VoiceState) {
            self.seen
                .lock()
                .unwrap()
                .push(format!("state {}", state.user_id));
        }
        fn on_voice_server(&self, server: &VoiceServerUpdate) {
            self.seen
                .lock()
                .unwrap()
                .push(format!("server {}", server.guild_id));
        }
        fn on_shard_session(&self, shard: u32, change: ShardSessionChange) {
            self.seen
                .lock()
                .unwrap()
                .push(format!("{shard} {change:?}"));
        }
    }

    struct Sink;
    impl Dispatch for Sink {
        fn try_dispatch(&self, _: Envelope) -> Result<(), Overflow> {
            Ok(())
        }
    }

    fn envelope(payload: Payload) -> Envelope {
        Envelope::new(0, rda_base::time::Mono::ZERO, payload)
    }

    fn event(kind: EventKind, json: serde_json::Value) -> Payload {
        let mut data = json.to_string().into_bytes();
        Payload::Event(DispatchEvent::from_json(kind, &mut data).unwrap())
    }

    #[test]
    fn forwards_own_voice_events_and_sessions() {
        let recorder = Arc::new(Recorder::default());
        let backend = Arc::new(Backend::new(
            Arc::clone(&recorder) as Arc<dyn VoiceConnector>
        ));
        let observed = Observed::new(backend, Arc::new(Sink), None);
        let state = |user: &str| {
            event(
                EventKind::VoiceStateUpdate,
                serde_json::json!({
                "guild_id": "7", "channel_id": "9", "user_id": user, "session_id": "s",
                "deaf": false, "mute": false, "self_deaf": false, "self_mute": false,
                "self_video": false, "suppress": false, "request_to_speak_timestamp": null}),
            )
        };
        observed.try_dispatch(envelope(state("42"))).unwrap();
        observed
            .try_dispatch(envelope(event(
                EventKind::Ready,
                serde_json::json!({
                "v": 10, "session_id": "s", "resume_gateway_url": "wss://x", "guilds": [],
                "user": {"id": "42", "username": "b", "discriminator": "0",
                         "global_name": null, "avatar": null},
                "application": {"id": "1", "flags": 0}}),
            )))
            .unwrap();
        observed.try_dispatch(envelope(state("5"))).unwrap();
        observed.try_dispatch(envelope(state("42"))).unwrap();
        observed
            .try_dispatch(envelope(event(
                EventKind::VoiceServerUpdate,
                serde_json::json!({"token": "t", "guild_id": "7", "endpoint": "e"}),
            )))
            .unwrap();
        // Lost for a moment, replaced by more shards, stopped for good.
        for (code, will_reconnect) in [(None, true), (Some(4011), false), (Some(4004), false)] {
            let notice = Lifecycle::disconnected(code, will_reconnect);
            observed
                .try_dispatch(envelope(Payload::Lifecycle(notice)))
                .unwrap();
        }
        assert_eq!(
            *recorder.seen.lock().unwrap(),
            [
                "0 Reidentified { user_id: Id<UserMarker>(42) }",
                "state 42",
                "server 7",
                "0 Offline",
                "0 Offline",
                "0 Closed"
            ]
        );
    }

    #[test]
    fn only_the_serving_generation_is_heard() {
        let recorder = Arc::new(Recorder::default());
        let backend = Arc::new(Backend::new(
            Arc::clone(&recorder) as Arc<dyn VoiceConnector>
        ));
        let serving = Arc::new(AtomicU64::new(0));
        let of = |generation| {
            let generation = Some((generation, Arc::clone(&serving)));
            Observed::new(Arc::clone(&backend), Arc::new(Sink), generation)
        };
        let (old, new) = (of(0), of(1));
        let server = || {
            event(
                EventKind::VoiceServerUpdate,
                serde_json::json!({"token": "t", "guild_id": "7", "endpoint": "e"}),
            )
        };
        let ready = |shard, seconds: u64| {
            let ready = event(
                EventKind::Ready,
                serde_json::json!({
                "v": 10, "session_id": "s", "resume_gateway_url": "wss://x", "guilds": [],
                "user": {"id": "42", "username": "b", "discriminator": "0",
                         "global_name": null, "avatar": null},
                "application": {"id": "1", "flags": 0}}),
            );
            Envelope::new(shard, Mono::from_nanos(seconds * 1_000_000_000), ready)
        };
        new.try_dispatch(ready(0, 1)).unwrap();
        new.try_dispatch(envelope(server())).unwrap();
        assert!(recorder.seen.lock().unwrap().is_empty());
        old.try_dispatch(envelope(server())).unwrap();

        // The new generation takes over. This process runs shards 1 and 2 of
        // 4, and shard 2 is away at that moment.
        serving.store(1, Ordering::Release);
        let now = Mono::from_nanos(5_000_000_000);
        backend.resharded(&(1..3), 4, |shard| shard != 2, now);
        old.try_dispatch(envelope(server())).unwrap();
        old.try_dispatch(envelope(Payload::Lifecycle(Lifecycle::disconnected(
            None, true,
        ))))
        .unwrap();
        // The session of shard 1 is told already. Shard 2 comes back, and
        // shard 1 later needs another session.
        for (shard, seconds) in [(1, 4), (2, 6), (1, 9)] {
            new.try_dispatch(ready(shard, seconds)).unwrap();
        }
        assert_eq!(
            *recorder.seen.lock().unwrap(),
            [
                "server 7",
                "0 Closed",
                "1 Reidentified { user_id: Id<UserMarker>(42) }",
                "2 Reidentified { user_id: Id<UserMarker>(42) }",
                "2 Offline",
                "3 Closed",
                "2 Reidentified { user_id: Id<UserMarker>(42) }",
                "1 Reidentified { user_id: Id<UserMarker>(42) }"
            ]
        );
    }

    /// Refuses the first `full` offers, like a dispatcher whose queue is
    /// full, then takes every event.
    struct Full {
        full: std::sync::atomic::AtomicUsize,
    }

    impl Dispatch for Full {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            use std::sync::atomic::Ordering::SeqCst;
            let mut left = self.full.load(SeqCst);
            let refuse = loop {
                if left == 0 {
                    break false;
                }
                match self
                    .full
                    .compare_exchange_weak(left, left - 1, SeqCst, SeqCst)
                {
                    Ok(_) => break true,
                    Err(actual) => left = actual,
                }
            };
            if refuse {
                Err(Overflow(envelope))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn an_event_offered_again_after_an_overflow_is_observed_once() {
        let recorder = Arc::new(Recorder::default());
        let full = Arc::new(Full {
            full: std::sync::atomic::AtomicUsize::new(0),
        });
        let backend = Arc::new(Backend::new(
            Arc::clone(&recorder) as Arc<dyn VoiceConnector>
        ));
        let observed = Observed::new(backend, Arc::clone(&full) as Arc<dyn Dispatch>, None);
        let set_full = |count| full.full.store(count, std::sync::atomic::Ordering::SeqCst);
        let ready = || {
            event(
                EventKind::Ready,
                serde_json::json!({
                "v": 10, "session_id": "s", "resume_gateway_url": "wss://x", "guilds": [],
                "user": {"id": "42", "username": "b", "discriminator": "0",
                         "global_name": null, "avatar": null},
                "application": {"id": "1", "flags": 0}}),
            )
        };
        let server = || {
            event(
                EventKind::VoiceServerUpdate,
                serde_json::json!({"token": "t", "guild_id": "7", "endpoint": "e"}),
            )
        };
        // The shard offers each event until the dispatcher takes it, as
        // the processing task does after an overflow.
        let offer = |mut envelope: Envelope, refusals: usize| {
            for _ in 0..refusals {
                envelope = observed.try_dispatch(envelope).unwrap_err().0;
            }
            observed.try_dispatch(envelope).unwrap();
        };
        let mut seq = 0;
        let mut sequenced = |payload| {
            seq += 1;
            let mut envelope = Envelope::new(0, rda_base::time::Mono::from_nanos(seq), payload);
            envelope.seq = Some(seq);
            envelope
        };
        let first = sequenced(ready());
        let second = sequenced(server());
        let third = sequenced(server());
        set_full(5);
        offer(first, 5);
        set_full(3);
        offer(second, 3);
        // The next event is observed, even one just like the last.
        offer(third, 0);
        // Envelopes of external sources have no sequence number.
        set_full(2);
        offer(envelope(server()), 2);
        assert_eq!(
            *recorder.seen.lock().unwrap(),
            [
                "0 Reidentified { user_id: Id<UserMarker>(42) }",
                "server 7",
                "server 7",
                "server 7"
            ]
        );
    }

    #[tokio::test]
    async fn sends_voice_states_on_the_guilds_shard() {
        let (first, first_control) = control::channel();
        let (second, second_control) = control::channel();
        let handles = vec![first, second];
        let sender = ShardVoiceSender {
            shards: Arc::new(move || handles.clone()),
        };
        // (7 >> 22) % 2 == 0: guild 7 is on shard 0.
        let guild = GuildId::new(7).unwrap();
        assert_eq!(sender.shard_of(guild), Some(0));
        let join = VoiceStateRequest::join(guild, ChannelId::new(9).unwrap()).self_deaf(true);
        sender.update_voice_state(join).unwrap();
        // Only the guild's shard matters: without shard 1 it still works,
        // without shard 0 the command is refused.
        drop(second_control);
        assert!(sender.update_voice_state(join).is_ok());
        drop(first_control);
        assert!(matches!(
            sender.update_voice_state(join),
            Err(VoiceSendError::Refused(_))
        ));

        let stopped = ShardVoiceSender {
            shards: Arc::new(Vec::new),
        };
        assert_eq!(
            stopped.update_voice_state(VoiceStateRequest::leave(guild)),
            Err(VoiceSendError::NotRunning)
        );
        assert_eq!(stopped.shard_of(guild), None);
    }

    #[cfg(feature = "lavalink")]
    #[tokio::test]
    async fn the_builder_connects_lavalink() {
        use rda_model::gateway::Intents;
        use rda_model::secret::Token;

        let lavalink = crate::lavalink::Lavalink::builder()
            .node(crate::lavalink::node::NodeConfig::new(
                "main",
                "localhost:2333",
                "pw",
            ))
            .build()
            .unwrap();
        let client = crate::client::Client::builder(Token::new("token").unwrap())
            .lavalink(lavalink)
            .build()
            .unwrap();
        assert!(client.intents().contains(Intents::GUILD_VOICE_STATES));
    }

    #[cfg(feature = "voice")]
    #[tokio::test]
    async fn the_builder_connects_the_voice_client() {
        use rda_model::gateway::Intents;
        use rda_model::secret::Token;

        let client = crate::client::Client::builder(Token::new("token").unwrap())
            .voice(super::Voice::new())
            .build()
            .unwrap();
        assert!(client.intents().contains(Intents::GUILD_VOICE_STATES));
    }
}
