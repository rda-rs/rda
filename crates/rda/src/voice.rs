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
//!   voice connections of the old one), resumes, or stops for good.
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
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::time::Mono;
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
use rda_gateway::shard::command::VoiceStateRequest;
use rda_gateway::shard::control::ShardHandle;
use rda_model::gateway::DispatchEvent;
use rda_model::id::{ChannelId, GuildId, UserId};

pub use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceSendError, VoiceShardSender,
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
    fn update_voice_state(
        &self,
        guild: GuildId,
        channel: Option<ChannelId>,
        self_mute: bool,
        self_deaf: bool,
    ) -> Result<(), VoiceSendError> {
        let shards = (self.shards)();
        let total = NonZeroU32::new(u32::try_from(shards.len()).unwrap_or(u32::MAX))
            .ok_or(VoiceSendError::NotRunning)?;
        let shard = usize::try_from(guild.shard_id(total)).unwrap_or(usize::MAX);
        let handle = shards.get(shard).ok_or(VoiceSendError::NoShard { guild })?;
        let request = match channel {
            Some(channel) => VoiceStateRequest::join(guild, channel),
            None => VoiceStateRequest::leave(guild),
        }
        .self_mute(self_mute)
        .self_deaf(self_deaf);
        handle
            .queue_voice_state(&request)
            .map_err(|error| VoiceSendError::Refused(error.to_string()))
    }

    fn shard_of(&self, guild: GuildId) -> Option<u32> {
        let total = NonZeroU32::new(u32::try_from((self.shards)().len()).ok()?)?;
        Some(guild.shard_id(total))
    }
}

/// Hands voice events to the connector before passing every event on.
///
/// Each event reaches the connector once. A shard offers an event the
/// dispatcher refused (it was full) again and again until it is taken;
/// those repeats are not observed again, since the connector acts on
/// every voice event it hears (a `READY` makes every call rejoin, a
/// `VOICE_SERVER_UPDATE` starts a new voice connection).
pub(crate) struct Observed {
    pub(crate) connector: Arc<dyn VoiceConnector>,
    /// The bot's user ID, from the first `READY`.
    pub(crate) user: Mutex<Option<UserId>>,
    pub(crate) inner: Arc<dyn Dispatch>,
    /// Per shard, the envelope the inner dispatcher refused last, by its
    /// sequence number and receive time: it was observed already.
    pub(crate) refused: Mutex<HashMap<u32, EnvelopeKey>>,
}

/// Tells an envelope offered again apart from the next one of its shard:
/// a shard offers its envelopes strictly in order, and repeats a refused
/// one until it is taken.
pub(crate) type EnvelopeKey = (Option<u64>, Mono);

impl Observed {
    fn observe(&self, envelope: &Envelope) {
        match &envelope.payload {
            Payload::Event(DispatchEvent::Ready(ready)) => {
                let user_id = ready.user.id;
                *self.user.lock().unwrap_or_else(PoisonError::into_inner) = Some(user_id);
                self.connector
                    .on_shard_session(envelope.shard, ShardSessionChange::Reidentified { user_id });
            }
            Payload::Event(DispatchEvent::Resumed) => {
                self.connector
                    .on_shard_session(envelope.shard, ShardSessionChange::Resumed);
            }
            Payload::Event(DispatchEvent::VoiceStateUpdate(state)) => {
                let own = *self.user.lock().unwrap_or_else(PoisonError::into_inner);
                if own == Some(state.user_id) {
                    self.connector.on_voice_state(state);
                }
            }
            Payload::Event(DispatchEvent::VoiceServerUpdate(server)) => {
                self.connector.on_voice_server(server);
            }
            Payload::Lifecycle(Lifecycle::Disconnected {
                will_reconnect: false,
                ..
            }) => {
                self.connector
                    .on_shard_session(envelope.shard, ShardSessionChange::Closed);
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
        let observed = Observed {
            connector: Arc::clone(&recorder) as Arc<dyn VoiceConnector>,
            user: Mutex::new(None),
            inner: Arc::new(Sink),
            refused: Mutex::default(),
        };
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
        observed
            .try_dispatch(envelope(Payload::Lifecycle(Lifecycle::Disconnected {
                code: Some(4004),
                will_reconnect: false,
            })))
            .unwrap();
        assert_eq!(
            *recorder.seen.lock().unwrap(),
            [
                "0 Reidentified { user_id: Id<UserMarker>(42) }",
                "state 42",
                "server 7",
                "0 Closed"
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
        let observed = Observed {
            connector: Arc::clone(&recorder) as Arc<dyn VoiceConnector>,
            user: Mutex::new(None),
            inner: Arc::clone(&full) as Arc<dyn Dispatch>,
            refused: Mutex::default(),
        };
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
        sender
            .update_voice_state(guild, Some(ChannelId::new(9).unwrap()), false, true)
            .unwrap();
        // Only the guild's shard matters: without shard 1 it still works,
        // without shard 0 the command is refused.
        drop(second_control);
        let join = Some(ChannelId::new(9).unwrap());
        assert!(sender.update_voice_state(guild, join, false, true).is_ok());
        drop(first_control);
        assert!(matches!(
            sender.update_voice_state(guild, join, false, true),
            Err(VoiceSendError::Refused(_))
        ));

        let stopped = ShardVoiceSender {
            shards: Arc::new(Vec::new),
        };
        assert_eq!(
            stopped.update_voice_state(guild, None, false, false),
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
