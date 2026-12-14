//! Scenario tests of the voice manager against the fake voice server, with
//! a fake main gateway that answers voice state updates.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rda_base::time::Clock;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceSendError, VoiceShardSender,
};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::voice::VoiceState;
use rda_rt::tokio::RealClock;
use serde_json::json;

use crate::crypto::{Cipher, Mode};
use crate::fake::{FakeVoice, KEY, SSRC, until};
use crate::input;
use crate::rtp::HEADER_LEN;
use crate::{CallEvent, CallEvents, CallState, DisconnectReason, TrackEnd, Voice, VoiceError};

pub(crate) const GUILD: u64 = 7;
pub(crate) const CHANNEL: u64 = 9;
pub(crate) const USER: u64 = 42;

pub(crate) fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

pub(crate) fn channel(id: u64) -> ChannelId {
    ChannelId::new(id).unwrap()
}

pub(crate) fn voice_state(channel: Option<u64>) -> VoiceState {
    serde_json::from_value(json!({
        "guild_id": GUILD.to_string(), "channel_id": channel.map(|c| c.to_string()),
        "user_id": USER.to_string(), "session_id": "voice-session",
        "deaf": false, "mute": false, "self_deaf": true, "self_mute": false,
        "self_video": false, "suppress": false, "request_to_speak_timestamp": null}))
    .unwrap()
}

pub(crate) fn voice_server(token: &str, endpoint: Option<&str>) -> VoiceServerUpdate {
    serde_json::from_value(
        json!({"token": token, "guild_id": GUILD.to_string(), "endpoint": endpoint}),
    )
    .unwrap()
}

/// The main gateway: records voice states and, while `answer` is set,
/// answers each with a voice state and a voice server update.
pub(crate) struct Gateway {
    pub(crate) sent: Mutex<Vec<Option<ChannelId>>>,
    pub(crate) answer: AtomicBool,
    tokens: AtomicU32,
    endpoint: String,
    voice: Mutex<Weak<Voice>>,
}

impl VoiceShardSender for Gateway {
    fn update_voice_state(
        &self,
        _guild: GuildId,
        channel: Option<ChannelId>,
        _mute: bool,
        deaf: bool,
    ) -> Result<(), VoiceSendError> {
        assert!(deaf || channel.is_none(), "the bot joins deafened");
        self.sent.lock().unwrap().push(channel);
        let voice = self.voice.lock().unwrap().upgrade();
        if let (Some(voice), true) = (voice, self.answer.load(Ordering::SeqCst)) {
            voice.on_voice_state(&voice_state(channel.map(|c| c.get())));
            if channel.is_some() {
                let token = self.tokens.fetch_add(1, Ordering::SeqCst);
                voice.on_voice_server(&voice_server(
                    &format!("token-{token}"),
                    Some(&self.endpoint),
                ));
            }
        }
        Ok(())
    }

    fn shard_of(&self, _guild: GuildId) -> Option<u32> {
        Some(0)
    }
}

pub(crate) struct Setup {
    pub(crate) fake: Arc<FakeVoice>,
    pub(crate) gateway: Arc<Gateway>,
    pub(crate) voice: Arc<Voice>,
}

pub(crate) async fn setup(join_timeout: Duration) -> Setup {
    let fake = FakeVoice::start().await;
    let voice = Arc::new(Voice::builder().join_timeout(join_timeout).plain().build());
    let gateway = Arc::new(Gateway {
        sent: Mutex::default(),
        answer: AtomicBool::new(true),
        tokens: AtomicU32::new(0),
        endpoint: fake.endpoint.clone(),
        voice: Mutex::new(Arc::downgrade(&voice)),
    });
    voice.attach(Arc::clone(&gateway) as Arc<dyn VoiceShardSender>);
    voice.on_shard_session(
        0,
        ShardSessionChange::Reidentified {
            user_id: UserId::new(USER).unwrap(),
        },
    );
    Setup {
        fake,
        gateway,
        voice,
    }
}

pub(crate) async fn next(events: &mut CallEvents) -> CallEvent {
    let clock = RealClock::new();
    tokio::select! {
        event = events.next() => event.expect("the call's events ended"),
        () = clock.sleep(Duration::from_secs(5)) => panic!("no call event"),
    }
}

#[tokio::test]
async fn plays_encrypted_frames_then_silence() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    assert_eq!(call.state(), CallState::Connected);
    assert_eq!(*gateway.sent.lock().unwrap(), [Some(channel(CHANNEL))]);
    assert_eq!(voice.call(guild()).unwrap().guild_id(), guild());

    let mut events = call.events();
    let frames: Vec<Vec<u8>> = (0..5u8).map(|n| vec![n; 10 + usize::from(n)]).collect();
    call.play_opus(input::frames(frames.clone()));
    assert_eq!(
        next(&mut events).await,
        CallEvent::TrackEnd(TrackEnd::Finished)
    );
    until("audio and silence", || fake.state().packets.len() == 10).await;
    until("speaking off", || fake.sent(5).len() == 2).await;

    let speaking: Vec<_> = fake
        .sent(5)
        .iter()
        .map(|m| m["d"]["speaking"].clone())
        .collect();
    assert_eq!(speaking, [1, 0]);
    let cipher = Cipher::new(Mode::Aes256Gcm, &KEY).unwrap();
    let packets = fake.state().packets.clone();
    let mut previous: Option<(u16, u32)> = None;
    for (index, packet) in packets.iter().enumerate() {
        assert_eq!(&packet[..2], &[0x80, 0x78]);
        assert_eq!(&packet[8..12], &SSRC.to_be_bytes());
        let sequence = u16::from_be_bytes([packet[2], packet[3]]);
        let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        if let Some((last_sequence, last_timestamp)) = previous {
            assert_eq!(sequence, last_sequence.wrapping_add(1));
            assert_eq!(timestamp, last_timestamp.wrapping_add(960));
        }
        previous = Some((sequence, timestamp));
        let nonce = u32::try_from(index).unwrap().to_be_bytes();
        assert_eq!(&packet[packet.len() - 4..], &nonce);
        let mut copy = packet.clone();
        let plain = cipher.open(&mut copy, HEADER_LEN).unwrap().to_vec();
        let expected = frames.get(index).cloned().unwrap_or(vec![0xF8, 0xFF, 0xFE]);
        assert_eq!(plain, expected, "packet {index}");
    }
    assert_eq!(call.stats().frames_sent, 10);

    call.leave().await;
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::Left)
    );
    assert!(voice.call(guild()).is_none());
    assert_eq!(gateway.sent.lock().unwrap().last(), Some(&None));
}

#[tokio::test]
async fn joining_needs_a_running_client_and_an_answer() {
    let unattached = Voice::new();
    assert_eq!(
        unattached
            .join(guild(), channel(CHANNEL))
            .await
            .unwrap_err(),
        VoiceError::NotAttached
    );

    let Setup { gateway, voice, .. } = setup(Duration::from_millis(200)).await;
    gateway.answer.store(false, Ordering::SeqCst);
    let clock = RealClock::new();
    let started = clock.mono();
    assert_eq!(
        voice.join(guild(), channel(CHANNEL)).await.unwrap_err(),
        VoiceError::Timeout { guild: guild() }
    );
    assert!(clock.mono().saturating_duration_since(started) >= Duration::from_millis(200));
    // The join is taken back.
    assert_eq!(
        *gateway.sent.lock().unwrap(),
        [Some(channel(CHANNEL)), None]
    );
    assert!(voice.call(guild()).is_none());
}
