//! The client against fake nodes: joining, playing, events and failover.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::Method;
use rda_base::time::Clock;
use rda_http::transport::Transport;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceSendError, VoiceShardSender,
};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::voice::VoiceState;
use serde_json::json;

use crate::fake::{FakeNet, FakeNode, PASSWORD, until};
use crate::model::Event;
use crate::node::NodeConfig;
use crate::{Error, Lavalink, LavalinkEvent};

/// Records the voice states the client sends.
#[derive(Default)]
struct Sender {
    sent: Mutex<Vec<(GuildId, Option<ChannelId>, bool)>>,
}

impl VoiceShardSender for Sender {
    fn update_voice_state(
        &self,
        guild: GuildId,
        channel: Option<ChannelId>,
        _self_mute: bool,
        self_deaf: bool,
    ) -> Result<(), VoiceSendError> {
        self.sent.lock().unwrap().push((guild, channel, self_deaf));
        Ok(())
    }

    fn shard_of(&self, _guild: GuildId) -> Option<u32> {
        Some(0)
    }
}

impl Sender {
    fn sent(&self) -> Vec<(GuildId, Option<ChannelId>, bool)> {
        self.sent.lock().unwrap().clone()
    }
}

fn guild() -> GuildId {
    GuildId::new(7).unwrap()
}

fn channel() -> ChannelId {
    ChannelId::new(9).unwrap()
}

fn voice_state(channel: Option<&str>) -> VoiceState {
    serde_json::from_value(json!({
        "guild_id": "7", "channel_id": channel, "user_id": "42", "session_id": "voice-session",
        "deaf": false, "mute": false, "self_deaf": true, "self_mute": false,
        "self_video": false, "suppress": false, "request_to_speak_timestamp": null
    }))
    .unwrap()
}

fn voice_server() -> VoiceServerUpdate {
    serde_json::from_value(
        json!({"token": "voice-token", "guild_id": "7", "endpoint": "voice.example:443"}),
    )
    .unwrap()
}

struct Setup {
    lavalink: Lavalink,
    sender: Arc<Sender>,
    nodes: Vec<Arc<FakeNode>>,
}

async fn setup(nodes: usize) -> Setup {
    let net = Arc::new(FakeNet::default());
    let mut builder = Lavalink::builder()
        .user_id(UserId::new(42).unwrap())
        .transport(Arc::clone(&net) as Arc<dyn Transport>)
        .voice_timeout(Duration::from_secs(3));
    let mut fakes = Vec::new();
    for index in 0..nodes {
        let (address, fake) = net.start_node().await;
        builder = builder.node(
            NodeConfig::new(format!("node-{index}"), address, PASSWORD)
                .reconnect_delays(Duration::from_millis(10), Duration::from_millis(50)),
        );
        fakes.push(fake);
    }
    let lavalink = builder.build().unwrap();
    let sender = Arc::new(Sender::default());
    lavalink.attach(Arc::clone(&sender) as Arc<dyn VoiceShardSender>);
    until("every node connected", || {
        lavalink.nodes().iter().all(|node| node.connected)
    })
    .await;
    Setup {
        lavalink,
        sender,
        nodes: fakes,
    }
}

/// Joins the test channel, answering with both voice events.
async fn join(setup: &Setup) -> crate::Player {
    let joining = tokio::spawn({
        let lavalink = setup.lavalink.clone();
        async move { lavalink.join(guild(), channel()).await }
    });
    until("the voice state", || !setup.sender.sent().is_empty()).await;
    assert_eq!(setup.sender.sent()[0], (guild(), Some(channel()), true));
    setup.lavalink.on_voice_server(&voice_server());
    setup.lavalink.on_voice_state(&voice_state(Some("9")));
    joining.await.unwrap().unwrap()
}

fn player_on(node: &FakeNode) -> Option<serde_json::Value> {
    node.state().players.get("7").cloned()
}

#[tokio::test]
async fn joins_plays_and_forwards_events() {
    let setup = setup(1).await;
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    let fake = &setup.nodes[0];
    let voice = player_on(fake).unwrap()["voice"].clone();
    assert_eq!(
        voice,
        json!({"token": "voice-token", "endpoint": "voice.example:443",
               "sessionId": "voice-session", "channelId": "9"})
    );

    let loaded = setup.lavalink.load("ytsearch:Lied").await.unwrap();
    let track = loaded.first().unwrap();
    let info = player.play(track).await.unwrap();
    assert_eq!(info.track.unwrap().info.title, "Lied");
    player.set_volume(5000).await.unwrap();
    assert_eq!(player_on(fake).unwrap()["volume"], 1000, "clamped");
    player.pause(true).await.unwrap();
    player.seek(Duration::from_secs(30)).await.unwrap();
    let snapshot = player.snapshot().unwrap();
    assert!(snapshot.paused);
    assert_eq!(snapshot.position, Duration::from_secs(30));
    assert_eq!(snapshot.node, "node-0");

    fake.push(
        &json!({"op": "event", "type": "TrackStartEvent", "guildId": "7",
        "track": crate::model::fixtures::track_json("Lied")}),
    );
    let Some(LavalinkEvent::Player(Event::TrackStart { guild_id, .. })) = events.recv().await
    else {
        panic!("a track start");
    };
    assert_eq!(guild_id, guild());

    player.stop().await.unwrap();
    assert!(player_on(fake).unwrap()["track"].is_null());
    player.destroy().await.unwrap();
    assert!(player_on(fake).is_none());
    assert_eq!(setup.sender.sent().last(), Some(&(guild(), None, false)));
    assert!(matches!(
        player.pause(false).await,
        Err(Error::NoPlayer { .. })
    ));
}

#[tokio::test]
async fn a_join_without_an_answer_times_out() {
    let setup = setup(1).await;
    let lavalink = setup.lavalink.clone();
    let clock = rda_rt::tokio::RealClock::new();
    let started = clock.mono();
    let error = lavalink.join(guild(), channel()).await.unwrap_err();
    assert!(matches!(error, Error::VoiceTimeout { .. }));
    assert!(clock.mono().saturating_duration_since(started) >= Duration::from_secs(3));
    assert!(lavalink.player(guild()).is_none());
    assert_eq!(
        setup.sender.sent().last(),
        Some(&(guild(), None, false)),
        "left again"
    );
}

#[tokio::test]
async fn players_move_when_their_node_goes_down() {
    let setup = setup(2).await;
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    let first = setup
        .nodes
        .iter()
        .position(|node| player_on(node).is_some())
        .unwrap();
    let other = 1 - first;
    let track = setup.lavalink.load("Song").await.unwrap();
    player.play(track.first().unwrap()).await.unwrap();

    setup.nodes[first].kill();
    until("the player on the other node", || {
        player_on(&setup.nodes[other]).is_some_and(|p| !p["track"].is_null())
    })
    .await;
    let moved = player_on(&setup.nodes[other]).unwrap();
    assert_eq!(moved["track"]["encoded"], "enc-Song");
    assert_eq!(moved["voice"]["sessionId"], "voice-session");
    assert_eq!(player.snapshot().unwrap().node, format!("node-{other}"));
    loop {
        match events.recv().await {
            Some(LavalinkEvent::PlayerMoved { from, to, .. }) => {
                assert_eq!(from, format!("node-{first}"));
                assert_eq!(to, format!("node-{other}"));
                break;
            }
            Some(_) => {}
            None => panic!("events ended"),
        }
    }
    player.pause(true).await.unwrap();
    assert_eq!(player_on(&setup.nodes[other]).unwrap()["paused"], true);
}

/// The next player event, other events skipped.
async fn next_player_event(events: &mut crate::Events) -> Event {
    loop {
        match events.recv().await {
            Some(LavalinkEvent::Player(event)) => return event,
            Some(_) => {}
            None => panic!("events ended"),
        }
    }
}

fn track_end(title: &str, reason: &str) -> serde_json::Value {
    json!({"op": "event", "type": "TrackEndEvent", "guildId": "7",
        "track": crate::model::fixtures::track_json(title), "reason": reason})
}

#[tokio::test]
async fn only_the_players_node_and_track_change_it() {
    let setup = setup(2).await;
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    let first = setup
        .nodes
        .iter()
        .position(|node| player_on(node).is_some())
        .unwrap();
    let (old, new) = (&setup.nodes[first], &setup.nodes[1 - first]);
    let song = setup.lavalink.load("Song").await.unwrap();
    player.play(song.first().unwrap()).await.unwrap();

    // The node drops out long enough for the player to move, then
    // resumes its session, which still runs the old copy of the player.
    old.state().down = true;
    old.drop_connection();
    until("the player on the other node", || {
        player_on(new).is_some_and(|p| !p["track"].is_null())
    })
    .await;
    old.state().down = false;
    until("the old node is back", || {
        setup.lavalink.nodes()[first].connected && old.is_connected()
    })
    .await;
    old.push(&json!({"op": "playerUpdate", "guildId": "7",
        "state": {"time": 1, "position": 900_000, "connected": true, "ping": 3}}));
    old.push(&track_end("Song", "cleanup"));
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(200))
        .await;
    new.push(
        &json!({"op": "event", "type": "TrackStartEvent", "guildId": "7",
        "track": crate::model::fixtures::track_json("Song")}),
    );
    assert!(matches!(
        next_player_event(&mut events).await,
        Event::TrackStart { .. }
    ));
    let snapshot = player.snapshot().unwrap();
    assert_eq!(snapshot.track.unwrap().encoded, "enc-Song");
    assert!(snapshot.position < Duration::from_secs(900));

    // The end of a replaced track, reported after its successor started,
    // leaves the successor.
    let other = setup.lavalink.load("Other").await.unwrap();
    player.play(other.first().unwrap()).await.unwrap();
    new.push(&track_end("Song", "replaced"));
    assert!(matches!(
        next_player_event(&mut events).await,
        Event::TrackEnd { .. }
    ));
    assert_eq!(
        player.snapshot().unwrap().track.unwrap().encoded,
        "enc-Other"
    );
    new.push(&track_end("Other", "finished"));
    assert!(matches!(
        next_player_event(&mut events).await,
        Event::TrackEnd { .. }
    ));
    assert!(player.snapshot().unwrap().track.is_none());
}

#[tokio::test]
async fn a_node_that_lost_its_session_gets_its_players_back() {
    let setup = setup(1).await;
    let player = join(&setup).await;
    let track = setup.lavalink.load("Song").await.unwrap();
    player.play(track.first().unwrap()).await.unwrap();
    let fake = &setup.nodes[0];

    // A short drop is resumed: nothing is sent again.
    let patches = fake
        .requests(&Method::PATCH, "/v4/sessions/session-1/players")
        .len();
    fake.drop_connection();
    until("the resumed session", || {
        fake.state().connections.len() == 2
    })
    .await;
    until("the node is back", || setup.lavalink.nodes()[0].connected).await;
    assert_eq!(
        fake.requests(&Method::PATCH, "/v4/sessions/session-1/players")
            .len(),
        patches
    );

    // A restart loses the session: the player is sent to the new one.
    fake.kill();
    until("the node is down", || !setup.lavalink.nodes()[0].connected).await;
    fake.state().down = false;
    until("the restored player", || {
        player_on(fake).is_some_and(|p| p["track"]["encoded"] == "enc-Song")
    })
    .await;
    assert_eq!(fake.state().session.as_deref(), Some("session-2"));
}

#[tokio::test]
async fn voice_events_keep_the_player_in_step() {
    let setup = setup(1).await;
    let mut events = setup.lavalink.events();
    let _player = join(&setup).await;

    // Another user's voice state is ignored.
    let mut other = voice_state(None);
    other.user_id = UserId::new(5).unwrap();
    setup.lavalink.on_voice_state(&other);
    assert!(setup.lavalink.player(guild()).is_some());

    // A new gateway session rejoins the channel.
    setup.lavalink.on_shard_session(
        0,
        ShardSessionChange::Reidentified {
            user_id: UserId::new(42).unwrap(),
        },
    );
    assert_eq!(
        setup.sender.sent().last(),
        Some(&(guild(), Some(channel()), true))
    );

    // A null endpoint waits for the next server update.
    let mut moving = voice_server();
    moving.endpoint = None;
    setup.lavalink.on_voice_server(&moving);

    // Being disconnected destroys the player.
    setup.lavalink.on_voice_state(&voice_state(None));
    loop {
        if let Some(LavalinkEvent::PlayerDisconnected { guild_id }) = events.recv().await {
            assert_eq!(guild_id, guild());
            break;
        }
    }
    assert!(setup.lavalink.player(guild()).is_none());
    until("the destroyed player", || {
        player_on(&setup.nodes[0]).is_none()
    })
    .await;
}

#[tokio::test]
async fn joining_needs_a_sender_and_nodes() {
    let lavalink = Lavalink::builder()
        .user_id(UserId::new(42).unwrap())
        .node(NodeConfig::new("a", "127.0.0.1:1", PASSWORD))
        .transport(Arc::new(FakeNet::default()) as Arc<dyn Transport>)
        .build()
        .unwrap();
    assert!(matches!(
        lavalink.join(guild(), channel()).await,
        Err(Error::NotAttached)
    ));
    lavalink.attach(Arc::new(Sender::default()) as Arc<dyn VoiceShardSender>);
    assert!(matches!(
        lavalink.join(guild(), channel()).await,
        Err(Error::NoNodes)
    ));
    assert!(matches!(Lavalink::builder().build(), Err(Error::NoNodes)));
    lavalink.shutdown();
}
