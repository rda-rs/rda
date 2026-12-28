//! The client against fake nodes: joining, playing, events and failover.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::Method;
use rda_base::time::Clock;
use rda_http::transport::Transport;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceSendError, VoiceShardSender, VoiceStateRequest,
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
    fn update_voice_state(&self, state: VoiceStateRequest) -> Result<(), VoiceSendError> {
        let sent = (state.guild_id, state.channel_id, state.self_deaf);
        self.sent.lock().unwrap().push(sent);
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
    setup_with(nodes, Duration::from_secs(3)).await
}

/// As [`setup`], with how long a rejoin may take.
async fn setup_with(nodes: usize, reconnect_timeout: Duration) -> Setup {
    let net = Arc::new(FakeNet::default());
    let mut builder = Lavalink::builder()
        .user_id(UserId::new(42).unwrap())
        .transport(Arc::clone(&net) as Arc<dyn Transport>)
        .join_timeout(Duration::from_secs(3))
        .reconnect_timeout(reconnect_timeout);
    let mut fakes = Vec::new();
    for index in 0..nodes {
        let (address, fake) = net.start_node().await;
        builder = builder.node(
            NodeConfig::new(format!("node-{index}"), address, PASSWORD)
                .reconnect_delays(Duration::from_millis(10), Duration::from_millis(50))
                // Players wait this long for a resume before they move.
                .resume_timeout(Duration::from_millis(400)),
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
    player.pause().await.unwrap();
    player.seek(Duration::from_secs(30)).await.unwrap();
    let snapshot = player.snapshot().unwrap();
    assert!(snapshot.paused);
    assert_eq!(snapshot.position, Duration::from_secs(30));
    assert_eq!(snapshot.node, "node-0");

    fake.push(
        &json!({"op": "event", "type": "TrackStartEvent", "guildId": "7",
        "track": crate::model::fixtures::track_json("Lied")}),
    );
    let Some(LavalinkEvent::Player(Event::TrackStart { guild_id, .. })) = events.next().await
    else {
        panic!("a track start");
    };
    assert_eq!(guild_id, guild());

    player.stop().await.unwrap();
    assert!(player_on(fake).unwrap()["track"].is_null());
    player.destroy().await.unwrap();
    assert!(player_on(fake).is_none());
    assert_eq!(setup.sender.sent().last(), Some(&(guild(), None, false)));
    assert!(matches!(player.resume().await, Err(Error::NoPlayer { .. })));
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
        match events.next().await {
            Some(LavalinkEvent::PlayerMoved { from, to, .. }) => {
                assert_eq!(from, format!("node-{first}"));
                assert_eq!(to, format!("node-{other}"));
                break;
            }
            Some(_) => {}
            None => panic!("events ended"),
        }
    }
    player.pause().await.unwrap();
    assert_eq!(player_on(&setup.nodes[other]).unwrap()["paused"], true);
}

#[tokio::test]
async fn nodes_players_and_tracks_are_counted() {
    use rda_base::metrics::{self, Registry};

    let setup = setup(2).await;
    let player = join(&setup).await;
    let first = (setup.nodes.iter())
        .position(|node| player_on(node).is_some())
        .unwrap();
    let node = format!("node-{first}");
    let registry = Arc::new(Registry::new());
    assert!(setup.lavalink.attach_metrics(registry.clone()));
    assert!(
        !setup.lavalink.attach_metrics(Arc::new(Registry::new())),
        "only the first sink is attached"
    );
    let value = |name, labels: &[&str]| registry.value(name, labels);
    let up = metrics::LAVALINK_NODE_UP;
    assert_eq!(value(up, &[&node]), Some(1.0), "connected before");

    let fake = &setup.nodes[first];
    fake.push(
        &json!({"op": "stats", "players": 3, "playingPlayers": 2, "uptime": 5,
        "memory": {}, "cpu": {"cores": 2, "systemLoad": 0.0, "lavalinkLoad": 0.0}}),
    );
    fake.push(
        &json!({"op": "event", "type": "TrackStuckEvent", "guildId": "7",
        "track": crate::model::fixtures::track_json("Song"), "thresholdMs": 10_000}),
    );
    let failures = metrics::LAVALINK_TRACK_FAILURES_TOTAL;
    until("the stuck track", || {
        value(failures, &[&node, "stuck"]) == Some(1.0)
    })
    .await;
    let playing = metrics::LAVALINK_NODE_PLAYING_PLAYERS;
    assert_eq!(value(playing, &[&node]), Some(2.0));
    assert_eq!(value(metrics::LAVALINK_NODE_PENALTY, &[&node]), Some(2.0));

    fake.kill();
    let moved = metrics::LAVALINK_PLAYERS_MOVED_TOTAL;
    until("the move", || value(moved, &[&node]) == Some(1.0)).await;
    assert_eq!(value(up, &[&node]), Some(0.0));
    let failures = metrics::LAVALINK_NODE_FAILURES_TOTAL;
    assert_eq!(value(failures, &[&node, "closed"]), Some(1.0));
    until("a failed attempt", || {
        value(failures, &[&node, "connect_fail"]).is_some()
    })
    .await;
    drop(player);
}

/// The next player event, other events skipped.
async fn next_player_event(events: &mut crate::Events) -> Event {
    loop {
        match events.next().await {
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
async fn players_stay_on_a_node_that_resumes_after_a_short_drop() {
    let setup = setup(2).await;
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    let first = setup
        .nodes
        .iter()
        .position(|node| player_on(node).is_some())
        .unwrap();
    let track = setup.lavalink.load("Song").await.unwrap();
    player.play(track.first().unwrap()).await.unwrap();
    setup.nodes[first].drop_connection();
    until("the resumed session", || {
        setup.nodes[first].state().connections.len() == 2 && setup.lavalink.nodes()[first].connected
    })
    .await;
    // Past the grace period the player is still where it was.
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(800))
        .await;
    assert_eq!(player.snapshot().unwrap().node, format!("node-{first}"));
    assert!(player_on(&setup.nodes[1 - first]).is_none());
    assert_eq!(
        setup.nodes[first].state().connections[1]["session-id"],
        "session-1"
    );
    loop {
        tokio::select! {
            event = events.next() => {
                assert!(
                    !matches!(event, Some(LavalinkEvent::PlayerMoved { .. })),
                    "the player moved: {event:?}"
                );
            }
            () = rda_rt::tokio::RealClock::new().sleep(Duration::from_millis(50)) => break,
        }
    }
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
        ShardSessionChange::reidentified(UserId::new(42).unwrap()),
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
        if let Some(LavalinkEvent::PlayerDisconnected { guild_id }) = events.next().await {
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

/// The voice connections the node got, in order.
fn voice_sent(node: &FakeNode) -> Vec<serde_json::Value> {
    node.requests(&Method::PATCH, "/v4/sessions/")
        .into_iter()
        .filter(|request| request.path.contains("/players/") && !request.body["voice"].is_null())
        .map(|request| request.body["voice"].clone())
        .collect()
}

fn voice_server_with(token: &str) -> VoiceServerUpdate {
    let mut server = voice_server();
    server.token = token.into();
    server
}

async fn pause_briefly() {
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(150))
        .await;
}

#[tokio::test]
async fn voice_connections_are_sent_once_and_never_stale() {
    let setup = setup(1).await;
    let _player = join(&setup).await;
    let fake = &setup.nodes[0];
    let lavalink = &setup.lavalink;
    assert_eq!(voice_sent(fake).len(), 1);

    // Mute and the same server again change nothing for the node.
    let mut muted = voice_state(Some("9"));
    muted.self_mute = true;
    lavalink.on_voice_state(&muted);
    lavalink.on_voice_server(&voice_server());
    lavalink.on_voice_server(&voice_server_with("token-2"));
    until("the new token", || voice_sent(fake).len() == 2).await;
    pause_briefly().await;
    assert_eq!(voice_sent(fake).len(), 2);
    assert_eq!(voice_sent(fake)[1]["token"], "token-2");

    // A move: the new channel's state alone is not sent with the old
    // channel's token.
    let moving = tokio::spawn({
        let lavalink = lavalink.clone();
        async move { lavalink.join(guild(), ChannelId::new(10).unwrap()).await }
    });
    until("the move", || setup.sender.sent().len() == 2).await;
    lavalink.on_voice_state(&voice_state(Some("10")));
    pause_briefly().await;
    assert_eq!(voice_sent(fake).len(), 2);
    assert!(!moving.is_finished());
    lavalink.on_voice_server(&voice_server_with("token-3"));
    moving.await.unwrap().unwrap();
    let sent = voice_sent(fake);
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[2]["token"], "token-3");
    assert_eq!(sent[2]["channelId"], "10");

    // A new gateway session: the state with the new session ID waits for
    // the new server.
    lavalink.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(42).unwrap()),
    );
    let mut rejoined = voice_state(Some("10"));
    rejoined.session_id = "voice-session-2".into();
    lavalink.on_voice_state(&rejoined);
    pause_briefly().await;
    assert_eq!(voice_sent(fake).len(), 3);
    lavalink.on_voice_server(&voice_server_with("token-4"));
    until("the voice connection", || voice_sent(fake).len() == 4).await;
    let sent = voice_sent(fake);
    assert_eq!(sent[3]["token"], "token-4");
    assert_eq!(sent[3]["sessionId"], "voice-session-2");
}

#[tokio::test]
async fn an_outdated_voice_send_that_lands_late_does_not_win() {
    let setup = setup(1).await;
    let _player = join(&setup).await;
    let fake = &setup.nodes[0];
    let lavalink = &setup.lavalink;
    assert_eq!(voice_sent(fake).len(), 1);

    // The node takes its time with the next voice connection; a newer one
    // arrives while that send is still in flight.
    fake.state()
        .voice_delays
        .push_back(Duration::from_millis(300));
    lavalink.on_voice_server(&voice_server_with("token-2"));
    until("the slow send", || fake.state().voice_held == 1).await;
    lavalink.on_voice_server(&voice_server_with("token-3"));
    until("both sends", || voice_sent(fake).len() == 3).await;
    pause_briefly().await;

    // The newer send waited for the older one, so it landed last and the
    // node keeps the newest voice connection.
    let tokens: Vec<serde_json::Value> = voice_sent(fake)
        .iter()
        .map(|voice| voice["token"].clone())
        .collect();
    assert_eq!(tokens[1..], ["token-2", "token-3"]);
    let player = fake.state().players[&guild().to_string()].clone();
    assert_eq!(player["voice"]["token"], "token-3");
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

/// The track the fake node plays for the test guild, by its encoded form.
fn playing_on(node: &FakeNode) -> Option<String> {
    player_on(node)?["track"]["encoded"]
        .as_str()
        .map(str::to_owned)
}

#[tokio::test]
async fn the_built_in_queue_plays_on_skips_and_stops() {
    use crate::player::Enqueued;
    use crate::queue::Repeat;

    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    let track = |title: &str| {
        let lavalink = setup.lavalink.clone();
        let title = title.to_owned();
        async move {
            lavalink
                .load(&title)
                .await
                .unwrap()
                .first()
                .cloned()
                .unwrap()
        }
    };

    assert_eq!(
        player.enqueue(track("A").await).await.unwrap(),
        Enqueued::Playing
    );
    assert_eq!(playing_on(fake).as_deref(), Some("enc-A"));
    assert_eq!(
        player.enqueue(track("B").await).await.unwrap(),
        Enqueued::Queued { position: 1 }
    );
    assert_eq!(
        player
            .enqueue_all([track("C").await, track("D").await])
            .await
            .unwrap(),
        Enqueued::Queued { position: 2 }
    );
    let titles = |player: &crate::Player| -> Vec<String> {
        player.queue().into_iter().map(|t| t.info.title).collect()
    };
    assert_eq!(titles(&player), ["B", "C", "D"]);
    assert_eq!(player.now_playing().unwrap().info.title, "A");

    // A finished track makes the next one play by itself.
    fake.push(&track_end("A", "finished"));
    next_player_event(&mut events).await;
    until("B plays", || playing_on(fake).as_deref() == Some("enc-B")).await;
    assert_eq!(player.now_playing().unwrap().info.title, "B");
    assert_eq!(titles(&player), ["C", "D"]);

    // A skip plays the next one; its `replaced` end starts nothing more.
    assert_eq!(player.skip().await.unwrap().unwrap().info.title, "C");
    assert_eq!(playing_on(fake).as_deref(), Some("enc-C"));
    fake.push(&track_end("B", "replaced"));
    next_player_event(&mut events).await;
    assert_eq!(player.now_playing().unwrap().info.title, "C");
    assert_eq!(titles(&player), ["D"]);

    // Repeating the queue puts finished and skipped tracks back.
    player.set_repeat(Repeat::Queue);
    assert_eq!(player.skip().await.unwrap().unwrap().info.title, "D");
    assert_eq!(titles(&player), ["C"]);
    assert_eq!(
        player
            .with_queue(|queue| queue.remove(0))
            .flatten()
            .unwrap()
            .info
            .title,
        "C"
    );

    // Stopping empties the queue; its `stopped` end starts nothing.
    player.enqueue(track("E").await).await.unwrap();
    player.stop().await.unwrap();
    assert!(player.queue().is_empty());
    assert!(playing_on(fake).is_none());
    fake.push(&track_end("D", "stopped"));
    next_player_event(&mut events).await;
    assert!(player.now_playing().is_none());
    // Nothing plays and the queue is empty: a skip just stops.
    assert!(player.skip().await.unwrap().is_none());

    player.destroy().await.unwrap();
    assert!(matches!(
        player.enqueue(track("F").await).await,
        Err(Error::NoPlayer { .. })
    ));
    assert!(player.queue().is_empty());
}

/// The track `title`, as the node loads it.
async fn load(setup: &Setup, title: &str) -> crate::model::track::Track {
    let loaded = setup.lavalink.load(title).await.unwrap();
    loaded.first().cloned().unwrap()
}

#[tokio::test]
async fn a_late_leave_does_not_end_the_next_player() {
    let setup = setup(1).await;
    let player = join(&setup).await;
    player.destroy().await.unwrap();
    // The leave's voice state arrives only after the next join.
    let sent = setup.sender.sent().len();
    let joining = tokio::spawn({
        let lavalink = setup.lavalink.clone();
        async move { lavalink.join(guild(), channel()).await }
    });
    until("the second join", || setup.sender.sent().len() > sent).await;
    setup.lavalink.on_voice_state(&voice_state(None));
    setup.lavalink.on_voice_server(&voice_server());
    setup.lavalink.on_voice_state(&voice_state(Some("9")));
    joining.await.unwrap().unwrap();
    assert!(setup.lavalink.player(guild()).is_some());
    // Once in the channel, a state without one is a disconnect.
    setup.lavalink.on_voice_state(&voice_state(None));
    assert!(setup.lavalink.player(guild()).is_none());
}

#[tokio::test]
async fn a_skip_the_node_refuses_changes_nothing() {
    use crate::queue::Repeat;

    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    for title in ["A", "B", "C"] {
        player.enqueue(load(&setup, title).await).await.unwrap();
    }
    player.set_repeat(Repeat::Queue);
    fake.state().refused.push("enc-B".into());
    let titles = || -> Vec<String> { player.queue().into_iter().map(|t| t.info.title).collect() };
    assert!(matches!(
        player.skip().await,
        Err(Error::Status { status: 400, .. })
    ));
    assert_eq!(player.now_playing().unwrap().info.title, "A");
    assert_eq!(titles(), ["B", "C"]);

    // The end of the track that played on still goes on with the queue,
    // past the one the node refuses.
    player.set_repeat(Repeat::Off);
    fake.push(&track_end("A", "finished"));
    next_player_event(&mut events).await;
    until("the track after the refused one", || {
        playing_on(fake).as_deref() == Some("enc-C")
    })
    .await;
    assert_eq!(player.now_playing().unwrap().info.title, "C");
    assert!(titles().is_empty());
}

#[tokio::test]
async fn a_node_that_is_busy_does_not_use_up_the_queue() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    for title in ["A", "B", "C"] {
        player.enqueue(load(&setup, title).await).await.unwrap();
    }
    fake.state().busy = 1;
    fake.push(&track_end("A", "finished"));
    next_player_event(&mut events).await;
    until("the next track", || {
        playing_on(fake).as_deref() == Some("enc-B")
    })
    .await;
    assert_eq!(player.queue().len(), 1, "C still waits");
}

#[tokio::test]
async fn changing_the_volume_while_the_next_track_waits_keeps_the_queue_going() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    for title in ["A", "B"] {
        player.enqueue(load(&setup, title).await).await.unwrap();
    }
    // The node plays nothing until B is tried again a second later, and
    // says so in its answers.
    fake.state().busy = 1;
    fake.state().players.get_mut("7").unwrap()["track"] = serde_json::Value::Null;
    fake.push(&track_end("A", "finished"));
    next_player_event(&mut events).await;
    until("the refused attempt", || fake.state().busy == 0).await;
    player.set_volume(50).await.unwrap();
    assert_eq!(player.now_playing().unwrap().info.title, "B");
    until("the next track", || {
        playing_on(fake).as_deref() == Some("enc-B")
    })
    .await;
    assert_eq!(player.snapshot().unwrap().volume, 50);
}

#[tokio::test]
async fn a_restore_is_tried_again_and_goes_on_where_the_node_was_lost() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let player = join(&setup).await;
    player.play(&load(&setup, "Song").await).await.unwrap();
    player.seek(Duration::from_secs(30)).await.unwrap();
    fake.kill();
    until("the node is down", || !setup.lavalink.nodes()[0].connected).await;
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(1500))
        .await;
    fake.state().busy = 1;
    fake.state().down = false;
    until("the restored player", || {
        playing_on(fake).as_deref() == Some("enc-Song")
    })
    .await;
    let restores = fake.requests(&Method::PATCH, "/v4/sessions/session-2/players");
    assert_eq!(restores.len(), 2, "the first one failed");
    for restore in restores {
        let position = restore.body["position"].as_u64().unwrap();
        assert!(
            (30_000..31_000).contains(&position),
            "the outage is not skipped: {position}"
        );
        assert_eq!(restore.body["voice"]["sessionId"], "voice-session");
    }
}

#[tokio::test]
async fn a_replaced_track_does_not_stop_the_same_song() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    for title in ["A", "A", "B"] {
        player.enqueue(load(&setup, title).await).await.unwrap();
    }
    player.skip().await.unwrap();
    fake.push(&track_end("A", "replaced"));
    next_player_event(&mut events).await;
    assert_eq!(player.now_playing().unwrap().info.title, "A");
    fake.push(&track_end("A", "finished"));
    until("the last track", || {
        playing_on(fake).as_deref() == Some("enc-B")
    })
    .await;
}

fn other_channel() -> ChannelId {
    ChannelId::new(10).unwrap()
}

/// Asks to join `channel` and waits until the voice state was sent.
async fn joining(
    setup: &Setup,
    channel: ChannelId,
) -> tokio::task::JoinHandle<Result<crate::Player, Error>> {
    let sent = setup.sender.sent().len();
    let lavalink = setup.lavalink.clone();
    let joining = tokio::spawn(async move { lavalink.join(guild(), channel).await });
    until("the voice state", || setup.sender.sent().len() > sent).await;
    joining
}

#[tokio::test]
async fn a_move_without_an_answer_leaves_the_player_alone() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let player = join(&setup).await;
    for title in ["A", "B"] {
        player.enqueue(load(&setup, title).await).await.unwrap();
    }
    // It is there already.
    setup.lavalink.join(guild(), channel()).await.unwrap();
    assert_eq!(setup.sender.sent().len(), 1);

    let refused = joining(&setup, other_channel()).await.await.unwrap();
    assert!(matches!(refused, Err(Error::VoiceTimeout { .. })));
    assert_eq!(setup.sender.sent().len(), 2, "no leave");
    let snapshot = player.snapshot().unwrap();
    assert_eq!(snapshot.channel_id, Some(channel()));
    assert_eq!(snapshot.track.unwrap().info.title, "A");
    assert_eq!(player.queue().len(), 1);
    assert_eq!(voice_sent(fake).len(), 1, "the connection is the same");

    // Nobody waits for the join any more.
    let gone = joining(&setup, other_channel()).await;
    gone.abort();
    assert!(gone.await.unwrap_err().is_cancelled());
    until("the old channel", || {
        player.snapshot().unwrap().channel_id == Some(channel())
    })
    .await;

    // A move that is answered.
    let moving = joining(&setup, other_channel()).await;
    setup.lavalink.on_voice_state(&voice_state(Some("9")));
    setup.lavalink.on_voice_state(&voice_state(Some("10")));
    setup
        .lavalink
        .on_voice_server(&voice_server_with("token-2"));
    moving.await.unwrap().unwrap();
    assert_eq!(voice_sent(fake)[1]["channelId"], "10");
    assert_eq!(setup.lavalink.players().len(), 1);
    assert_eq!(setup.lavalink.players()[0].guild_id(), guild());
}

#[tokio::test]
async fn the_timeout_of_an_old_join_does_not_end_a_newer_one() {
    let setup = setup(1).await;
    let first = joining(&setup, channel()).await;
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_secs(2))
        .await;
    let second = joining(&setup, other_channel()).await;
    assert!(first.await.unwrap().is_err());
    setup.lavalink.on_voice_state(&voice_state(Some("10")));
    setup.lavalink.on_voice_server(&voice_server());
    second.await.unwrap().unwrap();
    assert!(setup.lavalink.player(guild()).is_some());
    assert!(setup.sender.sent().iter().all(|(_, to, _)| to.is_some()));
}

#[tokio::test]
async fn a_node_that_hangs_does_not_hold_up_the_others() {
    let setup = setup(2).await;
    let _first = join(&setup).await;
    let other = GuildId::new(8).unwrap();
    let joining = tokio::spawn({
        let lavalink = setup.lavalink.clone();
        async move { lavalink.join(other, channel()).await }
    });
    until("the second join", || setup.sender.sent().len() == 2).await;
    let (mut state, mut server) = (voice_state(Some("9")), voice_server());
    state.guild_id = Some(other);
    server.guild_id = other;
    setup.lavalink.on_voice_state(&state);
    setup.lavalink.on_voice_server(&server);
    let player = joining.await.unwrap().unwrap();
    assert_eq!(player.snapshot().unwrap().node, "node-1");
    for title in ["A", "B"] {
        player.enqueue(load(&setup, title).await).await.unwrap();
    }

    // The first node restarts and does not answer the restore.
    let hangs = Duration::from_secs(4);
    setup.nodes[0].state().voice_delays.push_back(hangs);
    setup.nodes[0].kill();
    setup.nodes[0].state().down = false;
    until("the restore", || setup.nodes[0].state().voice_held == 1).await;
    let mut end = track_end("A", "finished");
    end["guildId"] = json!("8");
    setup.nodes[1].push(&end);
    let playing = || setup.nodes[1].state().players["8"]["track"]["encoded"] == "enc-B";
    for _ in 0..10 {
        pause_briefly().await;
        if playing() {
            return;
        }
    }
    panic!("the next track waits for the other node");
}

#[tokio::test]
async fn a_move_by_someone_else_waits_for_the_new_server() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let _player = join(&setup).await;
    setup.lavalink.on_voice_state(&voice_state(Some("10")));
    pause_briefly().await;
    assert_eq!(voice_sent(fake).len(), 1, "not with the old token");
    setup
        .lavalink
        .on_voice_server(&voice_server_with("token-2"));
    until("the voice connection", || voice_sent(fake).len() == 2).await;
    assert_eq!(voice_sent(fake)[1]["token"], "token-2");
    assert_eq!(voice_sent(fake)[1]["channelId"], "10");

    // No new server comes: the known one is tried after all.
    setup.lavalink.on_voice_state(&voice_state(Some("11")));
    until("the fallback", || voice_sent(fake).len() == 3).await;
    assert_eq!(voice_sent(fake)[2]["token"], "token-2");
}

#[tokio::test]
async fn a_late_leave_of_the_old_gateway_session_keeps_the_player() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let player = join(&setup).await;
    let user_id = UserId::new(42).unwrap();
    let new_session = ShardSessionChange::reidentified(user_id);
    setup.lavalink.on_shard_session(0, new_session);
    setup.lavalink.on_voice_state(&voice_state(None));
    let mut rejoined = voice_state(Some("9"));
    rejoined.session_id = "voice-session-2".into();
    setup.lavalink.on_voice_state(&rejoined);
    setup
        .lavalink
        .on_voice_server(&voice_server_with("token-2"));
    until("the voice connection", || voice_sent(fake).len() == 2).await;
    // Past the time a rejoin may take.
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(3_200))
        .await;
    assert!(player.snapshot().is_some());
}

#[tokio::test]
async fn a_voice_connection_discord_closed_is_asked_for_again() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let _player = join(&setup).await;
    let closed = |code: u16| {
        fake.push(
            &json!({"op": "event", "type": "WebSocketClosedEvent", "guildId": "7",
            "code": code, "reason": "", "byRemote": true}),
        );
    };
    closed(4014);
    pause_briefly().await;
    assert_eq!(setup.sender.sent().len(), 1);
    for tries in 1..=3 {
        closed(4006);
        until("the voice state", || setup.sender.sent().len() == 1 + tries).await;
        let token = format!("token-{tries}");
        setup.lavalink.on_voice_server(&voice_server_with(&token));
        until("the voice connection", || {
            voice_sent(fake).len() == 1 + tries
        })
        .await;
        pause_briefly().await;
    }
    closed(4006);
    pause_briefly().await;
    assert_eq!(setup.sender.sent().len(), 4, "not for ever");
}

#[tokio::test]
async fn a_track_that_fails_before_the_answer_does_not_block_the_queue() {
    use crate::player::Enqueued;

    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let player = join(&setup).await;
    fake.state().broken.push("enc-X".into());
    let broken = load(&setup, "X").await;
    player.enqueue(broken.clone()).await.unwrap();
    assert_eq!(player.now_playing(), None);
    player.play(&broken).await.unwrap();
    assert_eq!(player.now_playing(), None);
    let mut fine = load(&setup, "A").await;
    fine.user_data = json!({"by": 5});
    let added = player.enqueue(fine.clone()).await.unwrap();
    assert_eq!(added, Enqueued::Playing);

    // The track's own data is sent along.
    player.play(&fine).await.unwrap();
    assert_eq!(player_on(fake).unwrap()["track"]["userData"]["by"], 5);
    assert_eq!(player.now_playing().unwrap().user_data["by"], 5);

    // One the node refuses leaves the current one alone.
    fake.state().refused.push("enc-B".into());
    let refused = load(&setup, "B").await;
    assert!(player.play(&refused).await.is_err());
    assert_eq!(player.now_playing().unwrap().info.title, "A");
}

#[tokio::test]
async fn tracks_that_waited_longer_start_first() {
    use crate::player::Enqueued;

    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let player = join(&setup).await;
    fake.state().refused.push("enc-A".into());
    let playlist = [load(&setup, "A").await, load(&setup, "B").await];
    assert!(player.enqueue_all(playlist).await.is_err());
    let added = player.enqueue(load(&setup, "C").await).await.unwrap();
    assert_eq!(added, Enqueued::Queued { position: 1 });
    until("the waiting track", || {
        playing_on(fake).as_deref() == Some("enc-B")
    })
    .await;
    assert_eq!(player.queue()[0].info.title, "C");
}

#[tokio::test]
async fn a_pause_is_not_played_time() {
    let setup = setup(1).await;
    let player = join(&setup).await;
    player.play(&load(&setup, "Song").await).await.unwrap();
    player.seek(Duration::from_secs(30)).await.unwrap();
    let wait = async |millis| {
        rda_rt::tokio::RealClock::new()
            .sleep(Duration::from_millis(millis))
            .await;
    };
    let position = || player.snapshot().unwrap().position;
    wait(300).await;
    player.pause().await.unwrap();
    let paused_at = position();
    assert!(
        paused_at >= Duration::from_millis(30_300),
        "what played before the pause counts: {paused_at:?}"
    );
    wait(1200).await;
    assert_eq!(position(), paused_at, "it stands still");
    player.resume().await.unwrap();
    let resumed_at = position();
    assert!(
        resumed_at < paused_at + Duration::from_millis(900),
        "the pause is not skipped: {paused_at:?} then {resumed_at:?}"
    );
}

#[tokio::test]
async fn a_track_can_start_and_end_where_asked() {
    let setup = setup(2).await;
    let player = join(&setup).await;
    let song = load(&setup, "Song").await;
    player
        .play(&song)
        .start_at(Duration::from_secs(60))
        .end_at(Duration::from_secs(90))
        .paused()
        .user_data(json!({"by": 1}))
        .await
        .unwrap();
    let snapshot = player.snapshot().unwrap();
    assert!(snapshot.paused);
    assert_eq!(snapshot.position, Duration::from_secs(60));
    assert_eq!(snapshot.track.unwrap().user_data, json!({"by": 1}));
    assert_eq!(snapshot.repeat, crate::queue::Repeat::Off);

    // The other node ends it there as well.
    let sent = |node: usize| setup.nodes[node].requests(&Method::PATCH, "/v4/sessions/");
    let first = usize::from(sent(0).is_empty());
    let last = sent(first).pop().unwrap();
    assert_eq!(last.body["position"], 60_000);
    assert_eq!(last.body["endTime"], 90_000);
    setup.nodes[first].kill();
    until("the player on the other node", || {
        sent(1 - first)
            .iter()
            .any(|request| request.body["endTime"] == 90_000)
    })
    .await;

    // The next track has none of it.
    player.play(&song).await.unwrap();
    let last = sent(1 - first).pop().unwrap();
    assert_eq!(last.body["paused"], false);
    assert!(last.body.get("endTime").is_none());
}

#[tokio::test]
async fn saved_tracks_are_read_again() {
    let setup = setup(1).await;
    let song = load(&setup, "Übung").await;
    let read = setup.lavalink.decode_track(&song.encoded).await.unwrap();
    assert_eq!(read, song);
    let saved = [&*song.encoded, "enc-other"];
    let read = setup.lavalink.decode_tracks(&saved).await.unwrap();
    assert_eq!(read[1].info.title, "other");
    assert!(setup.lavalink.decode_track("broken").await.is_err());
}

#[tokio::test]
async fn a_join_lost_in_an_outage_is_sent_again() {
    let setup = setup(1).await;
    let waiting = joining(&setup, channel()).await;
    setup
        .lavalink
        .on_shard_session(0, ShardSessionChange::Resumed);
    let join = (guild(), Some(channel()), true);
    assert_eq!(setup.sender.sent(), [join, join]);
    setup.lavalink.on_voice_server(&voice_server());
    setup.lavalink.on_voice_state(&voice_state(Some("9")));
    waiting.await.unwrap().unwrap();

    // Nothing is missing now, and another shard's outage changes nothing.
    for shard in [0, 1] {
        setup
            .lavalink
            .on_shard_session(shard, ShardSessionChange::Resumed);
    }
    assert_eq!(setup.sender.sent().len(), 2);
}

#[tokio::test]
async fn a_shard_that_stops_ends_its_players() {
    let setup = setup(1).await;
    let mut events = setup.lavalink.events();
    let _player = join(&setup).await;
    setup
        .lavalink
        .on_shard_session(1, ShardSessionChange::Closed);
    assert!(setup.lavalink.player(guild()).is_some(), "another shard");
    setup
        .lavalink
        .on_shard_session(0, ShardSessionChange::Closed);
    assert!(setup.lavalink.player(guild()).is_none());
    loop {
        if let LavalinkEvent::PlayerDisconnected { guild_id } = events.next().await.unwrap() {
            assert_eq!(guild_id, guild());
            break;
        }
    }
    assert!(player_on(&setup.nodes[0]).is_none());
}

#[tokio::test]
async fn a_voice_connection_the_node_missed_is_sent_again() {
    let setup = setup(1).await;
    let fake = &setup.nodes[0];
    let _player = join(&setup).await;

    // The node answers with an error once.
    fake.state().busy = 1;
    setup
        .lavalink
        .on_voice_server(&voice_server_with("token-2"));
    until("the second try", || {
        player_on(fake).unwrap()["voice"]["token"] == "token-2"
    })
    .await;
    assert_eq!(fake.state().busy, 0);

    // The voice server changes while the node is away for a moment.
    fake.state().down = true;
    fake.drop_connection();
    until("the node is down", || !setup.lavalink.nodes()[0].connected).await;
    setup
        .lavalink
        .on_voice_server(&voice_server_with("token-3"));
    pause_briefly().await;
    fake.state().down = false;
    until("the voice connection after the resume", || {
        player_on(fake).unwrap()["voice"]["token"] == "token-3"
    })
    .await;
    assert_eq!(fake.state().session.as_deref(), Some("session-1"));
}

#[tokio::test]
async fn a_rejoin_discord_does_not_answer_ends_the_player() {
    let setup = setup(1).await;
    let mut events = setup.lavalink.events();
    let player = join(&setup).await;
    let session = |change| setup.lavalink.on_shard_session(0, change);
    let wait = |millis| async move {
        rda_rt::tokio::RealClock::new()
            .sleep(Duration::from_millis(millis))
            .await;
    };
    // The channel filled up while the shard got a new session, and then the
    // shard goes away: that time does not count.
    session(ShardSessionChange::reidentified(UserId::new(42).unwrap()));
    assert_eq!(setup.sender.sent().len(), 2);
    session(ShardSessionChange::Offline);
    wait(3_500).await;
    assert!(player.snapshot().is_some());
    session(ShardSessionChange::Resumed);
    assert_eq!(setup.sender.sent().len(), 3);
    loop {
        if let LavalinkEvent::PlayerDisconnected { guild_id } = events.next().await.unwrap() {
            assert_eq!(guild_id, guild());
            break;
        }
    }
    assert!(setup.lavalink.player(guild()).is_none());
    assert_eq!(setup.sender.sent().last(), Some(&(guild(), None, false)));
}

#[tokio::test]
async fn a_join_asks_again_when_a_rejoin_got_no_answer() {
    let setup = setup_with(1, Duration::from_secs(30)).await;
    let player = join(&setup).await;
    setup.lavalink.on_shard_session(
        0,
        ShardSessionChange::reidentified(UserId::new(42).unwrap()),
    );
    assert_eq!(setup.sender.sent().len(), 2);
    rda_rt::tokio::RealClock::new()
        .sleep(Duration::from_millis(3_100))
        .await;
    assert!(player.snapshot().is_some());
    let waiting = joining(&setup, channel()).await;
    assert_eq!(setup.sender.sent().len(), 3);
    let mut rejoined = voice_state(Some("9"));
    rejoined.session_id = "voice-session-2".into();
    setup.lavalink.on_voice_state(&rejoined);
    setup
        .lavalink
        .on_voice_server(&voice_server_with("token-2"));
    waiting.await.unwrap().unwrap();
}
