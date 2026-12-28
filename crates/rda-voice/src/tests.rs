//! Scenario tests of the voice manager against the fake voice server, with
//! a fake main gateway that answers voice state updates.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rda_base::time::Clock;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceSendError, VoiceShardSender, VoiceStateRequest,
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
    voice_state_in_session(channel, "voice-session")
}

/// The bot's voice state with voice session ID `session`.
pub(crate) fn voice_state_in_session(channel: Option<u64>, session: &str) -> VoiceState {
    serde_json::from_value(json!({
        "guild_id": GUILD.to_string(), "channel_id": channel.map(|c| c.to_string()),
        "user_id": USER.to_string(), "session_id": session,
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
    /// The mute and deafen flags of each voice state.
    flags: Mutex<Vec<(bool, bool)>>,
    /// Whether the bot should join undeafened (it receives audio).
    receive: bool,
    pub(crate) answer: AtomicBool,
    tokens: AtomicU32,
    endpoint: String,
    voice: Mutex<Weak<Voice>>,
}

impl VoiceShardSender for Gateway {
    fn update_voice_state(&self, state: VoiceStateRequest) -> Result<(), VoiceSendError> {
        let (channel, mute, deaf) = (state.channel_id, state.self_mute, state.self_deaf);
        let first = self.sent.lock().unwrap().is_empty();
        assert!(
            deaf != self.receive || !first,
            "the bot joins deafened unless it receives audio"
        );
        self.flags.lock().unwrap().push((mute, deaf));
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
    let builder = Voice::builder()
        .join_timeout(join_timeout)
        .reconnect_timeout(join_timeout);
    setup_with(builder, false).await
}

pub(crate) async fn setup_with(builder: crate::VoiceBuilder, receive: bool) -> Setup {
    let fake = FakeVoice::start().await;
    let voice = Arc::new(builder.plain().build());
    let gateway = Arc::new(Gateway {
        sent: Mutex::default(),
        flags: Mutex::default(),
        receive,
        answer: AtomicBool::new(true),
        tokens: AtomicU32::new(0),
        endpoint: fake.endpoint.clone(),
        voice: Mutex::new(Arc::downgrade(&voice)),
    });
    voice.attach(Arc::clone(&gateway) as Arc<dyn VoiceShardSender>);
    voice.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(USER).unwrap()),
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
    let track = call.play(input::frames(frames.clone()));
    assert_eq!(
        next(&mut events).await,
        CallEvent::TrackEnd {
            track: track.id(),
            reason: TrackEnd::Finished
        }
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
async fn a_call_shows_its_own_flags_channel_and_latency() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    fake.state().heartbeat_ms = 30.0;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    assert_eq!(call.channel_id(), Some(channel(CHANNEL)));
    assert!(!call.is_self_muted());
    assert!(call.is_self_deafened());
    until("a latency", || call.latency().is_some()).await;

    gateway.answer.store(false, Ordering::SeqCst);
    call.set_self_mute(true);
    until("the mute", || gateway.sent.lock().unwrap().len() == 2).await;
    // The same value again sends nothing.
    call.set_self_mute(true);
    call.set_self_deaf(false);
    until("the undeafen", || gateway.sent.lock().unwrap().len() == 3).await;
    assert_eq!(
        *gateway.flags.lock().unwrap(),
        [(false, true), (true, true), (true, false)]
    );
    assert_eq!(
        *gateway.sent.lock().unwrap(),
        [Some(channel(CHANNEL)); 3],
        "it stays in its channel"
    );
    assert_eq!(call.state(), CallState::Connected);

    // A move keeps the flags.
    gateway.answer.store(true, Ordering::SeqCst);
    voice.join(guild(), channel(CHANNEL + 1)).await.unwrap();
    until("the move", || {
        call.channel_id() == Some(channel(CHANNEL + 1))
    })
    .await;
    assert_eq!(gateway.flags.lock().unwrap().last(), Some(&(true, false)));

    call.leave().await;
    assert_eq!(call.channel_id(), None);
    assert_eq!(call.latency(), None);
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

#[tokio::test]
async fn a_blocked_udp_connection_is_named() {
    let Setup { fake, voice, .. } = setup(Duration::from_millis(500)).await;
    fake.state().udp_blocked = true;
    let refused = voice.join(guild(), channel(CHANNEL)).await.unwrap_err();
    assert_eq!(refused, VoiceError::NoUdp { guild: guild() });
    assert!(refused.to_string().contains("allow outgoing UDP"));
    assert!(voice.call(guild()).is_none());

    fake.state().udp_blocked = false;
    voice.join(guild(), channel(CHANNEL)).await.unwrap();
}

#[tokio::test]
async fn a_channel_that_requires_dave_ends_the_join() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    let registry = Arc::new(rda_base::metrics::Registry::new());
    assert!(voice.attach_metrics(registry.clone()));
    assert!(!voice.attach_metrics(Arc::new(rda_base::metrics::Registry::new())));
    fake.state().on_identify = Some(4017);
    assert_eq!(
        voice.join(guild(), channel(CHANNEL)).await.unwrap_err(),
        VoiceError::Disconnected {
            guild: guild(),
            reason: DisconnectReason::DaveRequired
        }
    );
    // The bot does not stay in the channel without a connection.
    assert_eq!(gateway.sent.lock().unwrap().last(), Some(&None));
    assert!(voice.call(guild()).is_none());
    assert_eq!(
        registry.value(rda_base::metrics::VOICE_DAVE_REQUIRED_TOTAL, &[]),
        Some(1.0)
    );
}

#[tokio::test]
async fn a_move_reconnects_with_a_fresh_session() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    // Joining another channel of the guild moves the call.
    let moved = voice.join(guild(), channel(CHANNEL + 1)).await.unwrap();
    assert_eq!(moved.guild_id(), call.guild_id());
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    let identifies = fake.sent(0);
    assert_eq!(identifies.len(), 2);
    assert_eq!(identifies[0]["d"]["token"], "token-0");
    assert_eq!(identifies[1]["d"]["token"], "token-1");
    assert!(fake.sent(7).is_empty(), "no resume across voice servers");
    assert_eq!(
        *gateway.sent.lock().unwrap(),
        [Some(channel(CHANNEL)), Some(channel(CHANNEL + 1))]
    );
    assert_eq!(call.state(), CallState::Connected);
}

#[tokio::test]
async fn a_voice_server_heard_again_keeps_the_connection() {
    let Setup { fake, voice, .. } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    // The same update again (for example offered twice by a busy shard)
    // changes nothing; a new token connects again.
    for _ in 0..5 {
        voice.on_voice_server(&voice_server("token-0", Some(&fake.endpoint)));
        voice.on_voice_state(&voice_state(Some(CHANNEL)));
    }
    let clock = RealClock::new();
    tokio::select! {
        event = events.next() => panic!("unexpected call event {event:?}"),
        () = clock.sleep(Duration::from_millis(300)) => {}
    }
    assert_eq!(fake.state().connections, 1, "no new voice connection");
    assert_eq!(call.state(), CallState::Connected);
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    let identifies = fake.sent(0);
    assert_eq!(identifies.len(), 2);
    assert_eq!(identifies[1]["d"]["token"], "token-new");
}

/// The session ID and token of the latest Identify.
fn last_identify(fake: &FakeVoice) -> (String, String) {
    let identifies = fake.sent(0);
    let identify = &identifies.last().expect("an identify")["d"];
    (
        identify["session_id"].as_str().unwrap().to_owned(),
        identify["token"].as_str().unwrap().to_owned(),
    )
}

/// Joins without the fake main gateway's answer; the test sends the
/// voice events.
async fn join_unanswered(
    setup: &Setup,
    channel_id: u64,
) -> tokio::task::JoinHandle<Result<crate::Call, VoiceError>> {
    setup.gateway.answer.store(false, Ordering::SeqCst);
    let sent = setup.gateway.sent.lock().unwrap().len();
    let voice = Arc::clone(&setup.voice);
    let joining = tokio::spawn(async move { voice.join(guild(), channel(channel_id)).await });
    until("the join", || {
        setup.gateway.sent.lock().unwrap().len() > sent
    })
    .await;
    joining
}

#[tokio::test]
async fn connects_with_the_session_of_the_voice_state_in_either_order() {
    let setup = setup(Duration::from_secs(5)).await;
    let (fake, voice) = (&setup.fake, &setup.voice);
    // The voice server update first, then the voice state.
    let joining = join_unanswered(&setup, CHANNEL).await;
    voice.on_voice_server(&voice_server("token-a", Some(&fake.endpoint)));
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL), "session-a"));
    let call = joining.await.unwrap().unwrap();
    assert_eq!(last_identify(fake), ("session-a".into(), "token-a".into()));
    let mut events = call.events();

    // A new main gateway session: the server update comes before the
    // state with the new session ID, and the call waits for both.
    voice.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(USER).unwrap()),
    );
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    voice.on_voice_server(&voice_server("token-b", Some(&fake.endpoint)));
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL), "session-b"));
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    assert_eq!(last_identify(fake), ("session-b".into(), "token-b".into()));

    // The other order after the next one.
    voice.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(USER).unwrap()),
    );
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL), "session-c"));
    voice.on_voice_server(&voice_server("token-c", Some(&fake.endpoint)));
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    assert_eq!(last_identify(fake), ("session-c".into(), "token-c".into()));
    let identifies = fake.sent(0).len();

    // A move: the server update of the new channel comes first.
    let moving = join_unanswered(&setup, CHANNEL + 1).await;
    voice.on_voice_server(&voice_server("token-d", Some(&fake.endpoint)));
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL + 1), "session-c"));
    moving.await.unwrap().unwrap();
    until("the new connection", || fake.sent(0).len() > identifies).await;
    assert_eq!(last_identify(fake), ("session-c".into(), "token-d".into()));
    // A move the other way round: the old server is not used for it.
    let identifies = fake.sent(0).len();
    let moving = join_unanswered(&setup, CHANNEL).await;
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL), "session-c"));
    voice.on_voice_server(&voice_server("token-e", Some(&fake.endpoint)));
    moving.await.unwrap().unwrap();
    until("the new connection", || fake.sent(0).len() > identifies).await;
    assert_eq!(fake.sent(0).len(), identifies + 1, "one new connection");
    assert_eq!(last_identify(fake), ("session-c".into(), "token-e".into()));

    // Joining the channel it is in: nothing to do.
    let sent = setup.gateway.sent.lock().unwrap().len();
    voice.join(guild(), channel(CHANNEL)).await.unwrap();
    assert_eq!(setup.gateway.sent.lock().unwrap().len(), sent);

    // Moved by someone else, with the server update first: the call
    // connects with it, then again with the session of the new state.
    voice.on_voice_server(&voice_server("token-f", Some(&fake.endpoint)));
    until("the new token", || last_identify(fake).1 == "token-f").await;
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL + 2), "session-f"));
    until("the new session", || last_identify(fake).0 == "session-f").await;
    assert_eq!(last_identify(fake).1, "token-f");
}

#[tokio::test]
async fn a_move_by_someone_else_waits_for_the_new_server() {
    let setup = setup(Duration::from_secs(8)).await;
    let (fake, voice) = (&setup.fake, &setup.voice);
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    setup.gateway.answer.store(false, Ordering::SeqCst);
    let mut events = call.events();
    voice.on_voice_state(&voice_state(Some(CHANNEL + 1)));
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    let clock = RealClock::new();
    clock.sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.sent(0).len(), 1, "not with the old token");
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    assert_eq!(last_identify(fake).1, "token-new");
    assert_eq!(fake.sent(0).len(), 2);
    assert_eq!(call.channel_id(), Some(channel(CHANNEL + 1)));

    // No new server comes: the known one is tried, and when it refuses the
    // old token, the call asks for a new one.
    fake.state().on_identify = Some(4004);
    let sent = setup.gateway.sent.lock().unwrap().len();
    voice.on_voice_state(&voice_state(Some(CHANNEL + 2)));
    until("the question", || {
        setup.gateway.sent.lock().unwrap().len() > sent
    })
    .await;
    assert_eq!(fake.sent(0).len(), 3);
    fake.state().on_identify = None;
    voice.on_voice_server(&voice_server("token-last", Some(&fake.endpoint)));
    until("the connection", || call.state() == CallState::Connected).await;
    assert_eq!(last_identify(fake).1, "token-last");

    // The server update of a move comes first, and is refused with the state
    // of the old channel.
    fake.state().on_identify = Some(4004);
    voice.on_voice_server(&voice_server("token-early", Some(&fake.endpoint)));
    until("the refusal", || fake.sent(0).len() == 5).await;
    clock.sleep(Duration::from_millis(100)).await;
    fake.state().on_identify = None;
    voice.on_voice_state(&voice_state(Some(CHANNEL + 3)));
    until("the connection", || {
        call.state() == CallState::Connected && fake.sent(0).len() == 6
    })
    .await;
}

#[tokio::test]
async fn a_late_leave_of_the_old_gateway_session_does_not_end_the_call() {
    let setup = setup(Duration::from_secs(2)).await;
    let (fake, voice) = (&setup.fake, &setup.voice);
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    setup.gateway.answer.store(false, Ordering::SeqCst);
    let mut events = call.events();
    let user_id = UserId::new(USER).unwrap();
    let new_session = ShardSessionChange::reidentified(user_id);
    voice.on_shard_session(0, new_session);
    voice.on_voice_state(&voice_state(None));
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL), "session-new"));
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(next(&mut events).await, CallEvent::Connected);

    // When the bot is really out, the call ends at its deadline.
    voice.on_shard_session(0, new_session);
    voice.on_voice_state(&voice_state(None));
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::Unreachable)
    );
}

#[tokio::test]
async fn a_failed_move_goes_on_sending_audio() {
    let setup = setup(Duration::from_millis(500)).await;
    let (fake, voice) = (&setup.fake, &setup.voice);
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let track = call.play(input::frames(std::iter::repeat_n(vec![1, 2, 3], 1000)));
    until("audio", || fake.state().packets.len() >= 3).await;
    setup.gateway.answer.store(false, Ordering::SeqCst);
    let refused = voice.join(guild(), channel(CHANNEL + 1)).await;
    assert_eq!(refused.unwrap_err(), VoiceError::Timeout { guild: guild() });
    assert_eq!(call.state(), CallState::Connected);
    assert_eq!(setup.gateway.sent.lock().unwrap().len(), 2, "no leave");
    let sent = fake.state().packets.len();
    until("more audio", || fake.state().packets.len() > sent + 3).await;
    assert_eq!(fake.sent(0).len(), 1, "the same connection");
    assert_eq!(track.end(), None);

    // The old connection is lost while the move is under way: the call asks
    // for a new one in its channel.
    let moving = join_unanswered(&setup, CHANNEL + 1).await;
    fake.close(4014);
    assert!(moving.await.unwrap().is_err());
    until("the question", || {
        setup.gateway.sent.lock().unwrap().last() == Some(&Some(channel(CHANNEL)))
    })
    .await;
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    until("the connection", || call.state() == CallState::Connected).await;
}

#[tokio::test]
async fn a_connection_lost_during_a_move_does_not_end_the_call_before_the_move() {
    let setup = setup(Duration::from_millis(500)).await;
    let (fake, voice) = (&setup.fake, &setup.voice);
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let first = join_unanswered(&setup, CHANNEL + 1).await;
    fake.close(4014);
    // A second join of the same channel waits longer than the lost
    // connection may take to come back.
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(300))
        .await;
    let second = voice.join(guild(), channel(CHANNEL + 1)).await;
    assert_eq!(second.unwrap_err(), VoiceError::Timeout { guild: guild() });
    assert!(first.await.unwrap().is_err());
    until("the question", || {
        setup.gateway.sent.lock().unwrap().last() == Some(&Some(channel(CHANNEL)))
    })
    .await;
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    until("the connection", || call.state() == CallState::Connected).await;
}

#[tokio::test]
async fn a_resume_keeps_playing() {
    let Setup { fake, voice, .. } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    let track = call.play(input::frames(std::iter::repeat_n(vec![1, 2, 3], 1000)));
    until("audio", || fake.state().packets.len() >= 3).await;
    let speaking = || fake.sent(5).last().map(|m| m["d"]["speaking"].clone());
    assert_eq!(speaking(), Some(1.into()));
    assert!(!call.is_priority());
    call.set_priority(true);
    assert!(call.is_priority());
    until("priority", || speaking() == Some(5.into())).await;
    fake.close(4015);
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    let sent = fake.state().packets.len();
    until("more audio", || fake.state().packets.len() >= sent + 3).await;
    assert_eq!(fake.sent(7).len(), 1);
    assert_eq!(fake.sent(0).len(), 1);
    // The microphone, the priority, and both again after the resume.
    assert_eq!(fake.sent(5).len(), 3);
    assert_eq!(speaking(), Some(5.into()));

    // Pausing ends the audio with five silence frames.
    call.pause();
    until("speaking off", || {
        fake.sent(5).last().is_some_and(|m| m["d"]["speaking"] == 0)
    })
    .await;
    let packets = fake.state().packets.clone();
    let cipher = Cipher::new(Mode::Aes256Gcm, &KEY).unwrap();
    let tail: Vec<Vec<u8>> = packets[packets.len() - 5..]
        .iter()
        .map(|packet| {
            cipher
                .open(&mut packet.clone(), HEADER_LEN)
                .unwrap()
                .to_vec()
        })
        .collect();
    assert_eq!(tail, vec![vec![0xF8, 0xFF, 0xFE]; 5]);
    call.resume();
    until("audio again", || fake.state().packets.len() > packets.len()).await;
    call.stop();
    assert_eq!(
        next(&mut events).await,
        CallEvent::TrackEnd {
            track: track.id(),
            reason: TrackEnd::Stopped
        }
    );
    assert_eq!(track.ended().await, TrackEnd::Stopped);
}

#[tokio::test]
async fn a_voice_server_that_keeps_failing_is_joined_again_a_few_times() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    // Every connection is closed right after Identify with a resumable
    // code: each session gives up after its retries and asks for a new
    // one, until the call stops asking.
    fake.state().on_identify = Some(4015);
    assert_eq!(
        voice.join(guild(), channel(CHANNEL)).await.unwrap_err(),
        VoiceError::Disconnected {
            guild: guild(),
            reason: DisconnectReason::Unreachable
        }
    );
    let join = Some(channel(CHANNEL));
    assert_eq!(
        *gateway.sent.lock().unwrap(),
        [join, join, join, join, None],
        "the join, three rejoins and the leave"
    );
    assert!(voice.call(guild()).is_none());
}

#[tokio::test]
async fn a_late_leave_does_not_end_the_next_call() {
    let setup = setup(Duration::from_secs(5)).await;
    let (fake, voice) = (&setup.fake, &setup.voice);
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    // Leave and join again at once; the leave's voice state (no channel)
    // arrives only after the new join was sent.
    setup.gateway.answer.store(false, Ordering::SeqCst);
    call.leave().await;
    let joining = join_unanswered(&setup, CHANNEL).await;
    voice.on_voice_state(&voice_state(None));
    voice.on_voice_state(&voice_state_in_session(Some(CHANNEL), "session-new"));
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    let call = joining.await.unwrap().unwrap();
    assert_eq!(call.state(), CallState::Connected);
    assert_eq!(
        last_identify(fake),
        ("session-new".into(), "token-new".into())
    );

    // Once in the channel, a state without one is a disconnect.
    let mut events = call.events();
    voice.on_voice_state(&voice_state(None));
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::Kicked)
    );
}

#[tokio::test]
async fn a_silent_call_keeps_its_udp_connection_open() {
    let setup = setup(Duration::from_secs(5)).await;
    let fake = &setup.fake;
    let call = setup.voice.join(guild(), channel(CHANNEL)).await.unwrap();
    until("keepalives without audio", || fake.state().keepalives >= 2).await;
    assert!(fake.state().packets.is_empty());
    call.leave().await;
    // A call that has ended is not joined again: a new one starts.
    let next = setup.voice.join(guild(), channel(CHANNEL)).await.unwrap();
    assert_eq!(next.state(), CallState::Connected);
    assert!(matches!(call.state(), CallState::Disconnected(_)));
}

#[tokio::test]
async fn being_disconnected_ends_the_call() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    // Another user's voice state changes nothing.
    let mut other = voice_state(None);
    other.user_id = UserId::new(5).unwrap();
    voice.on_voice_state(&other);
    // Kicked: the voice server closes with 4014 and the voice state shows
    // no channel.
    fake.close(4014);
    voice.on_voice_state(&voice_state(None));
    let event = next(&mut events).await;
    let event = if event == CallEvent::Reconnecting {
        next(&mut events).await
    } else {
        event
    };
    assert_eq!(event, CallEvent::Disconnected(DisconnectReason::Kicked));
    assert!(voice.call(guild()).is_none());
    assert_eq!(gateway.sent.lock().unwrap().len(), 1, "no leave sent");
}

#[tokio::test]
async fn a_4014_while_still_in_a_channel_waits_for_the_new_server() {
    let Setup { fake, voice, .. } = setup(Duration::from_millis(300)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    fake.close(4014);
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    voice.on_voice_server(&voice_server("token-new", Some(&fake.endpoint)));
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    assert_eq!(fake.sent(0)[1]["d"]["token"], "token-new");

    // Without a new server the call ends after the join timeout.
    fake.close(4022);
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::CallTerminated)
    );
}

#[tokio::test]
async fn a_join_during_a_shard_outage_reaches_the_channel_once_the_shard_is_back() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    let session = |change| voice.on_shard_session(0, change);
    let reidentified = ShardSessionChange::reidentified(UserId::new(USER).unwrap());
    let sent = || gateway.sent.lock().unwrap().clone();

    // The first join is lost with the old main gateway session.
    gateway.answer.store(false, Ordering::SeqCst);
    let joining = tokio::spawn({
        let voice = Arc::clone(&voice);
        async move { voice.join(guild(), channel(CHANNEL)).await }
    });
    until("the join", || sent().len() == 1).await;
    gateway.answer.store(true, Ordering::SeqCst);
    session(reidentified);
    let call = joining.await.unwrap().unwrap();

    // So is a move, and the voice session of the old channel is not taken
    // for the new one.
    gateway.answer.store(false, Ordering::SeqCst);
    let moving = tokio::spawn({
        let voice = Arc::clone(&voice);
        async move { voice.join(guild(), channel(CHANNEL + 1)).await }
    });
    until("the move", || sent().len() == 3).await;
    voice.on_voice_state(&voice_state(Some(CHANNEL)));
    gateway.answer.store(true, Ordering::SeqCst);
    session(ShardSessionChange::Resumed);
    moving.await.unwrap().unwrap();
    let (first, second) = (Some(channel(CHANNEL)), Some(channel(CHANNEL + 1)));
    assert_eq!(sent(), [first, first, second, second]);
    assert_eq!(call.state(), CallState::Connected);

    // Nothing is lost: nothing is sent again.
    session(ShardSessionChange::Resumed);
    session(reidentified);
    until("the rejoin", || sent().len() == 5).await;
    assert_eq!(sent()[4], second);
    until("the connection", || fake.sent(0).len() == 3).await;
}

#[tokio::test]
async fn a_call_outlasts_an_outage_of_its_shard() {
    let builder = Voice::builder()
        .join_timeout(Duration::from_secs(5))
        .reconnect_timeout(Duration::from_millis(400));
    let Setup {
        fake,
        gateway,
        voice,
    } = setup_with(builder, false).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    let clock = RealClock::new();

    // The network is gone: neither gateway answers.
    gateway.answer.store(false, Ordering::SeqCst);
    voice.on_shard_session(0, ShardSessionChange::Offline);
    fake.close(4006);
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    clock.sleep(Duration::from_millis(900)).await;
    assert_eq!(call.state(), CallState::Reconnecting);
    // Back: the voice state is sent again.
    gateway.answer.store(true, Ordering::SeqCst);
    voice.on_shard_session(0, ShardSessionChange::Resumed);
    assert_eq!(next(&mut events).await, CallEvent::Connected);

    // With the shard connected, the time runs.
    gateway.answer.store(false, Ordering::SeqCst);
    fake.close(4006);
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::Unreachable)
    );
}

#[tokio::test]
async fn a_join_asks_again_when_an_earlier_question_got_no_answer() {
    let builder = Voice::builder().join_timeout(Duration::from_millis(400));
    let Setup { gateway, voice, .. } = setup_with(builder, false).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let sent = || gateway.sent.lock().unwrap().len();
    // The channel filled up while the shard got a new session.
    gateway.answer.store(false, Ordering::SeqCst);
    voice.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(USER).unwrap()),
    );
    until("the rejoin", || sent() == 2).await;
    RealClock::new().sleep(Duration::from_millis(500)).await;
    assert_eq!(call.state(), CallState::Reconnecting);
    gateway.answer.store(true, Ordering::SeqCst);
    voice.join(guild(), channel(CHANNEL)).await.unwrap();
    assert_eq!(sent(), 3);
    assert_eq!(call.state(), CallState::Connected);
}

#[tokio::test]
async fn sessions_that_end_right_after_they_are_ready_are_not_joined_forever() {
    let Setup { fake, voice, .. } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    // discord: opcodes-and-status-codes.mdx, "Voice Close Event Codes":
    // 4006, the session is no longer valid.
    for _ in 0..3 {
        fake.close(4006);
        assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
        assert_eq!(next(&mut events).await, CallEvent::Connected);
    }
    fake.close(4006);
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::Unreachable)
    );
    // The handles still exist, but there is nothing more to come.
    assert_eq!(events.next().await, None);
    assert_eq!(call.events().next().await, None);
}

#[tokio::test]
async fn a_new_gateway_session_rejoins() {
    let Setup {
        fake,
        gateway,
        voice,
    } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    voice.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(USER).unwrap()),
    );
    assert_eq!(next(&mut events).await, CallEvent::Reconnecting);
    assert_eq!(next(&mut events).await, CallEvent::Connected);
    assert_eq!(
        *gateway.sent.lock().unwrap(),
        [Some(channel(CHANNEL)), Some(channel(CHANNEL))]
    );
    assert_eq!(fake.sent(0).len(), 2);

    voice.on_shard_session(0, ShardSessionChange::Closed);
    assert_eq!(
        next(&mut events).await,
        CallEvent::Disconnected(DisconnectReason::ShardClosed)
    );
}

#[cfg(feature = "dave")]
#[tokio::test]
async fn plays_end_to_end_encrypted_frames_in_a_dave_call() {
    use crate::fake::dave::Peer;
    use crate::fake::{DAVE_CHANNEL, WELCOME_TRANSITION};

    let registry = Arc::new(rda_base::metrics::Registry::new());
    let Setup { fake, voice, .. } = setup_with(
        Voice::builder()
            .join_timeout(Duration::from_secs(5))
            .metrics(registry.clone()),
        false,
    )
    .await;
    fake.state().dave = Some(Peer::new());
    // The join completes once the bot is in the MLS group and the
    // welcome's transition was executed.
    let call = voice.join(guild(), channel(DAVE_CHANNEL)).await.unwrap();
    assert_eq!(call.state(), CallState::Connected);
    assert_eq!(fake.sent(0)[0]["d"]["max_dave_protocol_version"], 1);
    assert_eq!(fake.sent(23)[0]["d"]["transition_id"], WELCOME_TRANSITION);
    let key_packages = fake.state().binary.clone();
    assert_eq!(key_packages.len(), 1);
    assert_eq!(key_packages[0][0], 26);

    let mut events = call.events();
    let frames: Vec<Vec<u8>> = (0..3u8).map(|n| vec![n + 1; 20]).collect();
    let track = call.play(input::frames(frames.clone()));
    assert_eq!(
        next(&mut events).await,
        CallEvent::TrackEnd {
            track: track.id(),
            reason: TrackEnd::Finished
        }
    );
    until("audio and silence", || fake.state().packets.len() == 8).await;
    let cipher = Cipher::new(Mode::Aes256Gcm, &KEY).unwrap();
    let packets = fake.state().packets.clone();
    for (index, packet) in packets.iter().enumerate() {
        let mut copy = packet.clone();
        let frame = cipher.open(&mut copy, HEADER_LEN).unwrap().to_vec();
        match frames.get(index) {
            Some(expected) => {
                assert_eq!(&frame[frame.len() - 2..], &[0xFA, 0xFA], "packet {index}");
                let plain = fake.state().dave.as_mut().unwrap().decrypt(&frame);
                assert_eq!(&plain, expected, "packet {index}");
            }
            // Opus silence frames are sent as they are.
            None => assert_eq!(frame, [0xF8, 0xFF, 0xFE], "packet {index}"),
        }
    }
    assert_eq!(call.stats().frames_sent, 8);
    assert_eq!(
        registry.value(rda_base::metrics::VOICE_DAVE_TRANSITIONS_TOTAL, &[]),
        Some(1.0)
    );

    // Both members see the same privacy code and verification code.
    let peer_code = fake.state().dave.as_ref().unwrap().privacy_code();
    let code = call
        .voice_privacy_code()
        .expect("an encrypted call has a code");
    assert_eq!(code.len(), 30);
    assert!(code.bytes().all(|digit| digit.is_ascii_digit()), "{code}");
    assert_eq!(Some(code), peer_code);
    let verification = call
        .verification_code(UserId::new(crate::fake::PEER).unwrap())
        .await
        .unwrap();
    assert_eq!(verification.len(), 45);
    assert_eq!(
        verification,
        fake.state().dave.as_ref().unwrap().verification_code()
    );
    assert_eq!(
        call.verification_code(UserId::new(5).unwrap()).await,
        Err(crate::VerificationError::NotInGroup)
    );
    call.leave().await;
    assert_eq!(call.voice_privacy_code(), None);
    assert_eq!(
        call.verification_code(UserId::new(crate::fake::PEER).unwrap())
            .await,
        Err(crate::VerificationError::NotConnected)
    );
}

#[cfg(feature = "mixer")]
#[tokio::test]
async fn mixes_two_tracks_into_one_stream() {
    use crate::codec::tests::sine;
    use crate::codec::{Decoder, FRAME_LEN, FRAME_SAMPLES, MAX_PACKET_LEN};
    use crate::input::Pcm;

    let tone = |amplitude: f32| -> Vec<f32> {
        (0..5)
            .flat_map(|n| sine(amplitude, n * FRAME_SAMPLES))
            .collect()
    };
    let Setup { fake, voice, .. } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    // Paused, so both tracks start with the same frame.
    call.pause();
    let quiet = call.play(Pcm::new(tone(0.2)));
    let loud = call.play(Pcm::new(tone(0.3)));
    call.resume();
    assert_eq!(quiet.ended().await, TrackEnd::Finished);
    assert_eq!(loud.ended().await, TrackEnd::Finished);
    until("audio and silence", || fake.state().packets.len() == 10).await;

    let cipher = Cipher::new(Mode::Aes256Gcm, &KEY).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut pcm = vec![0.0; MAX_PACKET_LEN];
    let packets = fake.state().packets.clone();
    let mut energies = Vec::new();
    for packet in &packets[..5] {
        let mut copy = packet.clone();
        let opus = cipher.open(&mut copy, HEADER_LEN).unwrap().to_vec();
        assert_eq!(decoder.decode(&opus, &mut pcm).unwrap(), FRAME_LEN);
        energies.push(pcm[..FRAME_LEN].iter().map(|s| s * s).sum::<f32>() / FRAME_LEN as f32);
    }
    // Both tones in phase: the energy of one sine of amplitude 0.5
    // (0.125), once the decoder has settled.
    for energy in &energies[2..] {
        assert!((0.1..0.15).contains(energy), "{energies:?}");
    }
    assert_eq!(call.stats().frames_sent, 10);
}

#[cfg(feature = "receive")]
mod receiving {
    use super::*;
    use crate::codec::tests::sine;
    use crate::codec::{Encoder, FRAME_LEN, FRAME_SAMPLES};
    use crate::receive::{Consent, RecordError, Recording};

    const SPEAKER: u64 = 77;
    const SPEAKER_SSRC: u32 = 99;
    const OTHER: u64 = 88;
    const OTHER_SSRC: u32 = 98;

    fn user(id: u64) -> UserId {
        UserId::new(id).unwrap()
    }

    async fn receiving() -> Setup {
        setup_with(
            Voice::builder()
                .join_timeout(Duration::from_secs(5))
                .receive(),
            true,
        )
        .await
    }

    /// `count` Opus frames of a 440 Hz tone.
    fn tone(count: usize) -> Vec<Vec<u8>> {
        let mut encoder = Encoder::new().unwrap();
        (0..count)
            .map(|n| {
                let mut packet = Vec::new();
                encoder
                    .encode(&sine(0.5, n * FRAME_SAMPLES), &mut packet)
                    .unwrap();
                packet
            })
            .collect()
    }

    async fn next_frame(recording: &mut Recording) -> Arc<crate::receive::VoiceFrame> {
        let clock = RealClock::new();
        tokio::select! {
            frame = recording.next() => frame.expect("the recording ended"),
            () = clock.sleep(Duration::from_secs(5)) => panic!("no frame"),
        }
    }

    #[tokio::test]
    async fn receives_reorders_and_decodes_the_audio_of_consenting_users() {
        let Setup { fake, voice, .. } = receiving().await;
        let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
        let mut events = call.events();
        for (user, ssrc) in [(SPEAKER, SPEAKER_SSRC), (OTHER, OTHER_SSRC)] {
            fake.push(
                &json!({"op": 5, "d": {"user_id": user.to_string(), "ssrc": ssrc,
                "speaking": 1}}),
            );
        }
        let mut recording = Recording::start(&call, Consent::per_user([user(SPEAKER)]))
            .await
            .unwrap();
        assert!(recording.records(user(SPEAKER)));
        assert!(!recording.records(user(OTHER)));
        until("the speaking payloads", || {
            call.receive_shared()
                .is_some_and(|shared| shared.connected().len() == 2)
        })
        .await;

        let frames = tone(6);
        // Out of order: 2 overtakes 1. Frame 4 never arrives.
        for index in [0usize, 2, 1, 3, 5] {
            let sequence = 100 + u16::try_from(index).unwrap();
            let timestamp = 5_000 + u32::try_from(index).unwrap() * 960;
            fake.send_audio(SPEAKER_SSRC, sequence, timestamp, &frames[index])
                .await;
            // The other user has no consent: never recorded.
            fake.send_audio(OTHER_SSRC, sequence, timestamp, &frames[index])
                .await;
        }
        // An SSRC nobody announced is ignored.
        fake.send_audio(5, 1, 1, &frames[0]).await;

        let mut received = Vec::new();
        for _ in 0..6 {
            let frame = next_frame(&mut recording).await;
            assert_eq!(frame.user, user(SPEAKER));
            assert_eq!(frame.pcm.len(), FRAME_LEN);
            received.push((frame.sequence, frame.is_concealed()));
        }
        assert_eq!(
            received,
            [
                (100, false),
                (101, false),
                (102, false),
                (103, false),
                (104, true),
                (105, false)
            ]
        );
        assert_eq!(
            next(&mut events).await,
            CallEvent::SpeakingStart {
                user: user(SPEAKER)
            }
        );

        fake.push(&json!({"op": 13, "d": {"user_id": SPEAKER.to_string()}}));
        loop {
            if next(&mut events).await
                == (CallEvent::ClientDisconnect {
                    user: user(SPEAKER),
                })
            {
                break;
            }
        }
        recording.stop();
    }

    #[tokio::test]
    async fn asks_only_for_the_audio_of_recorded_users() {
        let Setup { fake, voice, .. } = receiving().await;
        let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
        for (user, ssrc) in [(SPEAKER, SPEAKER_SSRC), (OTHER, OTHER_SSRC)] {
            fake.push(
                &json!({"op": 5, "d": {"user_id": user.to_string(), "ssrc": ssrc,
                "speaking": 1}}),
            );
        }
        until("the speaking payloads", || {
            call.receive_shared()
                .is_some_and(|shared| shared.connected().len() == 2)
        })
        .await;
        // Without a recording the server's default (everyone) stays.
        assert!(fake.sent(15).is_empty());

        let only = Recording::start(&call, Consent::per_user([user(SPEAKER)]))
            .await
            .unwrap();
        until("the first wants", || fake.sent(15).len() == 1).await;
        assert_eq!(fake.sent(15)[0]["d"], json!({"any": 0, "99": 100}));

        // A recording of everyone needs everyone's audio again.
        let everyone = Recording::start(&call, Consent::externally_obtained())
            .await
            .unwrap();
        until("everyone", || fake.sent(15).len() == 2).await;
        assert_eq!(fake.sent(15)[1]["d"], json!({"any": 100}));
        drop(everyone);
        until("back to one user", || fake.sent(15).len() == 3).await;
        assert_eq!(fake.sent(15)[2]["d"], json!({"any": 0, "99": 100}));

        // A new SSRC of the recorded user is asked for too.
        fake.push(
            &json!({"op": 5, "d": {"user_id": SPEAKER.to_string(), "ssrc": 97,
            "speaking": 1}}),
        );
        until("the new SSRC", || fake.sent(15).len() == 4).await;
        assert_eq!(
            fake.sent(15)[3]["d"],
            json!({"any": 0, "97": 100, "99": 100})
        );
        only.stop();
        until("the default again", || fake.sent(15).len() == 5).await;
        assert_eq!(fake.sent(15)[4]["d"], json!({"any": 100}));
    }

    #[tokio::test]
    async fn recording_needs_receive_and_consent() {
        let Setup { voice, .. } = setup(Duration::from_secs(5)).await;
        let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
        let error = Recording::start(&call, Consent::externally_obtained())
            .await
            .unwrap_err();
        assert_eq!(error, RecordError::ReceiveDisabled);
        assert!(error.to_string().contains("receive()"));

        let Setup { fake, voice, .. } = receiving().await;
        let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
        fake.push(&json!({"op": 11, "d": {"user_ids": [SPEAKER.to_string()]}}));
        until("the members", || {
            call.receive_shared()
                .is_some_and(|shared| !shared.connected().is_empty())
        })
        .await;

        // A notice that cannot be posted: nothing is recorded.
        let failing = Consent::announced("Recording.", |_| async {
            Err::<(), _>("missing permission")
        });
        let error = Recording::start(&call, failing).await.unwrap_err();
        assert_eq!(
            error,
            RecordError::Announce("missing permission".to_owned())
        );

        let posted = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&posted);
        let consent = Consent::announced("This channel is being recorded.", move |notice| {
            assert_eq!(notice, "This channel is being recorded.");
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok::<(), String>(()) }
        });
        let recording = Recording::start(&call, consent).await.unwrap();
        assert_eq!(posted.load(Ordering::SeqCst), 1);
        // Present at the notice: recorded. Joined later: only after a new
        // notice.
        assert!(recording.records(user(SPEAKER)));
        fake.push(
            &json!({"op": 5, "d": {"user_id": OTHER.to_string(), "ssrc": OTHER_SSRC,
            "speaking": 1}}),
        );
        until("the late member", || {
            call.receive_shared()
                .is_some_and(|shared| shared.connected().len() == 2)
        })
        .await;
        assert!(!recording.records(user(OTHER)));
        recording.announce_again().await.unwrap();
        assert_eq!(posted.load(Ordering::SeqCst), 2);
        assert!(recording.records(user(OTHER)));

        // One who leaves needs a new notice, also when nobody told that
        // they left: a new voice session only tells who is there.
        let shared = call.receive_shared().unwrap();
        fake.push(&json!({"op": 13, "d": {"user_id": OTHER.to_string()}}));
        until("the leave", || !recording.records(user(OTHER))).await;
        assert!(recording.records(user(SPEAKER)));
        shared.clear();
        assert!(recording.records(user(SPEAKER)), "not known yet");
        shared.forget_absent();
        assert!(!recording.records(user(SPEAKER)));

        let per_user = Recording::start(&call, Consent::per_user([user(OTHER)]))
            .await
            .unwrap();
        assert_eq!(
            per_user.announce_again().await,
            Err(RecordError::NotAnnounced)
        );
        assert!(!per_user.records(user(SPEAKER)));

        // The call ends while the notice is posted, or before.
        let ending = call.clone();
        let consent = Consent::announced("Recording.", move |_| {
            let call = ending.clone();
            async move {
                call.leave().await;
                Ok::<(), String>(())
            }
        });
        for consent in [consent, Consent::externally_obtained()] {
            let ended = Recording::start(&call, consent).await.unwrap_err();
            assert_eq!(ended, RecordError::CallEnded);
        }
        assert_eq!(
            recording.announce_again().await,
            Err(RecordError::CallEnded)
        );
    }

    #[cfg(feature = "dave")]
    #[tokio::test]
    async fn decrypts_end_to_end_encrypted_audio_and_recovers_from_failures() {
        use crate::fake::dave::Peer;
        use crate::fake::{DAVE_CHANNEL, PEER};

        let Setup { fake, voice, .. } = receiving().await;
        fake.state().dave = Some(Peer::new());
        let call = voice.join(guild(), channel(DAVE_CHANNEL)).await.unwrap();
        fake.push(
            &json!({"op": 5, "d": {"user_id": PEER.to_string(), "ssrc": SPEAKER_SSRC,
            "speaking": 1}}),
        );
        let mut recording = Recording::start(&call, Consent::externally_obtained())
            .await
            .unwrap();
        until("the speaking payload", || {
            call.receive_shared()
                .is_some_and(|shared| shared.user_of(SPEAKER_SSRC).is_some())
        })
        .await;

        let frames = tone(4);
        for (index, frame) in frames.iter().enumerate() {
            let encrypted = fake.state().dave.as_mut().unwrap().encrypt(frame);
            assert_ne!(&encrypted, frame);
            let index = u16::try_from(index).unwrap();
            fake.send_audio(SPEAKER_SSRC, index, u32::from(index) * 960, &encrypted)
                .await;
        }
        for expected in &frames {
            let frame = next_frame(&mut recording).await;
            assert_eq!(frame.user, user(PEER));
            assert_eq!(frame.opus.as_ref(), Some(expected));
        }

        // Frames that keep failing to decrypt outside a transition: the
        // bot declares the group invalid and sends a new key package.
        let key_packages = {
            let mut state = fake.state();
            state.dave.as_mut().unwrap().welcomes = false;
            state.binary.len()
        };
        for index in 0..40u16 {
            let mut garbage = vec![7; 30];
            garbage.extend_from_slice(&[0xFA, 0xFA]);
            fake.send_audio(SPEAKER_SSRC, 10 + index, 0, &garbage).await;
        }
        until("the recovery", || !fake.sent(31).is_empty()).await;
        assert_eq!(
            fake.sent(31)[0]["d"]["transition_id"],
            crate::fake::WELCOME_TRANSITION
        );
        until("a new key package", || {
            fake.state().binary.len() > key_packages
        })
        .await;
        assert!(recording.undecryptable_packets() > 36);
    }
}

#[tokio::test]
async fn a_paused_track_ends_when_it_is_stopped() {
    let Setup { voice, .. } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    let track = call.play(input::frames(vec![[0xF8, 0xFF, 0xFE]; 1_000]));
    track.pause();
    track.stop();
    assert_eq!(
        next(&mut events).await,
        CallEvent::TrackEnd {
            track: track.id(),
            reason: TrackEnd::Stopped
        }
    );
    assert_eq!(track.ended().await, TrackEnd::Stopped);
}

#[tokio::test]
async fn the_bot_leaves_a_channel_in_which_it_is_alone() {
    let alone = Duration::from_millis(300);
    let builder = Voice::builder()
        .join_timeout(Duration::from_secs(5))
        .leave_when_empty(alone);
    let Setup {
        fake,
        gateway,
        voice,
    } = setup_with(builder, false).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut events = call.events();
    // Somebody is there: the bot itself does not count.
    fake.push(&json!({"op": 11, "seq": 10, "d": {"user_ids": ["5", USER.to_string()]}}));
    let clock = RealClock::new();
    clock.sleep(alone * 3).await;
    assert_eq!(call.state(), CallState::Connected);

    let left = clock.mono();
    fake.push(&json!({"op": 13, "seq": 11, "d": {"user_id": "5"}}));
    loop {
        if let CallEvent::Disconnected(reason) = next(&mut events).await {
            assert_eq!(reason, DisconnectReason::Empty);
            break;
        }
    }
    assert!(clock.mono().saturating_duration_since(left) >= alone);
    assert_eq!(gateway.sent.lock().unwrap().last(), Some(&None));
    assert!(voice.call(guild()).is_none());
}

#[cfg(feature = "mixer")]
#[tokio::test]
async fn the_bitrate_of_a_call_decides_the_size_of_its_packets() {
    use crate::codec::FRAME_SAMPLES;
    use crate::codec::tests::sine;
    use crate::input::Pcm;

    // A tone with noise in it, which needs many bits.
    let noisy = || -> Vec<f32> {
        let mut samples: Vec<f32> = (0..10).flat_map(|n| sine(0.5, n * FRAME_SAMPLES)).collect();
        for (at, sample) in samples.iter_mut().enumerate() {
            *sample += (at * 7919 % 1000) as f32 / 5000.0;
        }
        samples
    };
    let Setup { fake, voice, .. } = setup(Duration::from_secs(5)).await;
    let call = voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let mut sizes = Vec::new();
    for bitrate in [None, Some(16_000)] {
        if let Some(bitrate) = bitrate {
            call.set_bitrate(bitrate);
        }
        let before = fake.state().packets.len();
        assert_eq!(
            call.play(Pcm::new(noisy())).ended().await,
            TrackEnd::Finished
        );
        // Ten frames of audio and five of silence.
        until("audio and silence", || {
            fake.state().packets.len() == before + 15
        })
        .await;
        let state = fake.state();
        let audio = &state.packets[before..before + 10];
        sizes.push(audio.iter().map(Vec::len).sum::<usize>());
    }
    assert!(sizes[1] + 500 < sizes[0], "{sizes:?}");
}
