//! Live resharding against a fake gateway: close code 4011 starts a new
//! generation of shards, and across the cut-over every event reaches the
//! handlers exactly once.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
// The test waits in real time for the client it runs.
#![allow(clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::client::{BotPresence, Client};
use rda::event::MessageDelete;
use rda::voice::{ShardSessionChange, VoiceConnector, VoiceShardSender, VoiceStateRequest};
use rda_base::time::Clock;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;
use rda_model::voice::VoiceState;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(20);

const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 0, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": []}"#;

fn gateway_bot(url: &str, shards: u32) -> String {
    format!(
        r#"{{"url": "{url}", "shards": {shards}, "session_start_limit": {{"total": 1000,
        "remaining": 1000, "reset_after": 0, "max_concurrency": 16}}}}"#
    )
}

fn deleted(id: u64) -> String {
    format!(r#"{{"id": "{id}", "channel_id": "20", "guild_id": "5"}}"#)
}

/// Accepts `count` shard connections, says HELLO and reads each IDENTIFY;
/// returns them by shard number.
async fn connect(gateway: &FakeGateway, count: u32, total: u32) -> Vec<Connection> {
    let identified = identify(gateway, count, total).await;
    identified.into_iter().map(|(shard, _)| shard).collect()
}

/// As [`connect`], with the status each shard identified with.
async fn identify(
    gateway: &FakeGateway,
    count: u32,
    total: u32,
) -> Vec<(Connection, Option<String>)> {
    let mut connections: Vec<_> = (0..count).map(|_| None).collect();
    for _ in 0..count {
        let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
        connection.hello(45_000).await.unwrap();
        let identify = timeout(LIMIT, connection.expect_op(2))
            .await
            .unwrap()
            .unwrap();
        let identify: serde_json::Value = serde_json::from_str(&identify).unwrap();
        let shard = &identify["d"]["shard"];
        assert_eq!(shard[1], total, "{identify}");
        let number = usize::try_from(shard[0].as_u64().unwrap()).unwrap();
        let status = identify["d"]["presence"]["status"].as_str();
        connections[number] = Some((connection, status.map(str::to_owned)));
    }
    connections.into_iter().map(Option::unwrap).collect()
}

/// The status of the next presence `shard` sends.
async fn presence(shard: &mut Connection) -> String {
    let update = timeout(LIMIT, shard.expect_op(3))
        .await
        .expect("the shard sends a presence")
        .unwrap();
    let update: serde_json::Value = serde_json::from_str(&update).unwrap();
    update["d"]["status"].as_str().unwrap().to_owned()
}

/// Waits until `seen` holds `count` events.
async fn wait_for(seen: &Mutex<Vec<u64>>, count: usize) {
    timeout(LIMIT, async {
        while seen.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {count} events, got {:?}", seen.lock().unwrap()));
}

#[tokio::test]
async fn sharding_required_starts_a_new_generation_without_losing_or_repeating_events() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 2)),
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 3)),
    );
    let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
    let handled = Arc::clone(&seen);
    let token = Token::new("abc.def").unwrap();
    let client = Client::builder(token.clone())
        .on(move |event: MessageDelete| {
            let handled = Arc::clone(&handled);
            async move {
                handled.lock().unwrap().push(event.id.get());
                Ok(())
            }
        })
        .build()
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter): (Http, _) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, clock)
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .run_with_http(http, async {
                    let _ = stopped.await;
                })
                .await
        }
    });

    // Generation 0: two shards.
    let mut old = connect(&gateway, 2, 2).await;
    for (number, connection) in old.iter_mut().enumerate() {
        connection
            .ready(&format!("old-{number}"), "")
            .await
            .unwrap();
    }
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(1))
        .await
        .unwrap();
    old[1]
        .dispatch("MESSAGE_DELETE", &deleted(2))
        .await
        .unwrap();
    wait_for(&seen, 2).await;

    // Shard 1 needs more shards; shard 0 keeps running.
    old[1].close(4011, "Sharding required").await.unwrap();
    let mut new = connect(&gateway, 3, 3).await;
    new[0].ready("new-0", "").await.unwrap();
    new[1].ready("new-1", "").await.unwrap();
    // Both generations deliver event 3; the old shard first.
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(3))
        .await
        .unwrap();
    wait_for(&seen, 3).await;
    new[1]
        .dispatch("MESSAGE_DELETE", &deleted(3))
        .await
        .unwrap();
    // The new generation's copy of event 7 comes late, after the cut-over.
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(7))
        .await
        .unwrap();
    wait_for(&seen, 4).await;
    // Event 5 reaches both generations around the cut-over.
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(5))
        .await
        .unwrap();
    // Shard 0 loses its connection before the last one is ready: the old
    // generation serves on until shard 0 is back.
    new[0].close(4000, "Unknown error").await.unwrap();
    let mut back = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    back.hello(45_000).await.unwrap();
    timeout(LIMIT, back.expect_op(6)).await.unwrap().unwrap();
    new[2].ready("new-2", "").await.unwrap();
    assert!(
        timeout(Duration::from_millis(500), old[0].expect_close())
            .await
            .is_err(),
        "the old shard still serves"
    );
    back.set_seq(1);
    back.dispatch("RESUMED", "{}").await.unwrap();
    new[0] = back;
    new[2]
        .dispatch("MESSAGE_DELETE", &deleted(5))
        .await
        .unwrap();

    // Every new shard is connected: the old generation closes.
    let code = timeout(LIMIT, old[0].expect_close())
        .await
        .unwrap()
        .unwrap();
    assert!(code.is_some(), "the old shard closed its connection");
    new[0]
        .dispatch("MESSAGE_DELETE", &deleted(4))
        .await
        .unwrap();
    // A late copy from the new generation of what the old one delivered.
    // Each generation delivers an event once; a second copy from the same
    // one would be another event.
    new[0]
        .dispatch("MESSAGE_DELETE", &deleted(7))
        .await
        .unwrap();
    new[2]
        .dispatch("MESSAGE_DELETE", &deleted(6))
        .await
        .unwrap();
    wait_for(&seen, 7).await;
    // The last event of each shard: a repeat would be handled before it.
    for (shard, id) in [(0, 8), (1, 9), (2, 10)] {
        let last = deleted(id);
        new[shard].dispatch("MESSAGE_DELETE", &last).await.unwrap();
    }
    timeout(LIMIT, async {
        while !(8..=10).all(|id| seen.lock().unwrap().contains(&id)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the last events are handled");

    let mut ids = seen.lock().unwrap().clone();
    ids.sort_unstable();
    let once: Vec<u64> = (1..=10).collect();
    assert_eq!(ids, once, "each event exactly once");
    assert_eq!(
        discord.calls_to(Method::Get, "/gateway/bot").len(),
        2,
        "the shard count was read again"
    );

    let _ = stop.send(());
    timeout(LIMIT, running)
        .await
        .unwrap()
        .unwrap()
        .expect("a clean shutdown");
}

#[tokio::test]
async fn a_changed_presence_stays_across_a_reshard() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 2)),
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 3)),
    );
    let token = Token::new("abc.def").unwrap();
    let client = Client::builder(token.clone())
        .on(|_: MessageDelete| async { Ok(()) })
        .presence(BotPresence::online())
        .build()
        .unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter): (Http, _) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, Arc::new(RealClock::new()))
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .run_with_http(http, async {
                    let _ = stopped.await;
                })
                .await
        }
    });
    let mut old = Vec::new();
    for (mut shard, status) in identify(&gateway, 2, 2).await {
        assert_eq!(status.as_deref(), Some("online"));
        shard.ready("old", "").await.unwrap();
        old.push(shard);
    }
    client.set_presence(BotPresence::idle()).await.unwrap();
    assert_eq!(presence(&mut old[0]).await, "idle");
    assert_eq!(presence(&mut old[1]).await, "idle");
    client
        .set_shard_presence(1, BotPresence::invisible())
        .await
        .unwrap();
    assert_eq!(presence(&mut old[1]).await, "invisible");

    // The new shards identify with what `set_presence` gave last; what one
    // shard of the old count showed is over.
    old[1].close(4011, "Sharding required").await.unwrap();
    let mut new = Vec::new();
    for (shard, status) in identify(&gateway, 3, 3).await {
        assert_eq!(status.as_deref(), Some("idle"));
        new.push(shard);
    }
    new[0].ready("new-0", "").await.unwrap();
    new[1].ready("new-1", "").await.unwrap();
    // Changed while the new shards still connect: they show it too, once
    // they serve.
    client.set_presence(BotPresence::dnd()).await.unwrap();
    assert_eq!(presence(&mut old[0]).await, "dnd");
    new[2].ready("new-2", "").await.unwrap();
    for shard in &mut new {
        assert_eq!(presence(shard).await, "dnd");
    }

    let _ = stop.send(());
    timeout(LIMIT, running)
        .await
        .unwrap()
        .unwrap()
        .expect("a clean shutdown");
}

/// Four times 2^22: shard 0 of two, shard 1 of three.
const VOICE_GUILD: u64 = 4 << 22;

/// A voice backend that writes down what it hears of the shards.
#[derive(Default)]
struct VoiceNotes {
    sender: Mutex<Option<Arc<dyn VoiceShardSender>>>,
    heard: Mutex<Vec<String>>,
}

impl VoiceNotes {
    fn note(&self, what: String) {
        self.heard.lock().unwrap().push(what);
    }

    /// Waits until `count` things were heard, and takes them, sorted: the
    /// shards of one generation report in any order.
    async fn take(&self, count: usize) -> Vec<String> {
        timeout(LIMIT, async {
            while self.heard.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {count}, got {:?}", self.heard.lock().unwrap()));
        let mut heard = std::mem::take(&mut *self.heard.lock().unwrap());
        heard.sort();
        heard
    }
}

impl VoiceConnector for VoiceNotes {
    fn attach(&self, sender: Arc<dyn VoiceShardSender>) {
        *self.sender.lock().unwrap() = Some(sender);
    }

    fn on_voice_state(&self, _: &VoiceState) {}

    fn on_voice_server(&self, server: &VoiceServerUpdate) {
        self.note(format!("server {}", server.token.as_str()));
    }

    fn on_shard_session(&self, shard: u32, change: ShardSessionChange) {
        let sender = self.sender.lock().unwrap().clone().unwrap();
        let guild = GuildId::new(VOICE_GUILD).unwrap();
        match change {
            ShardSessionChange::Reidentified { .. } => {
                let calls = if sender.shard_of(guild) == Some(shard) {
                    // As a backend joins its calls again.
                    let channel = ChannelId::new(9).unwrap();
                    sender
                        .update_voice_state(VoiceStateRequest::join(guild, channel))
                        .unwrap();
                    " with the call"
                } else {
                    ""
                };
                self.note(format!("new session of {shard}{calls}"));
            }
            other => self.note(format!("{other:?} {shard}")),
        }
    }
}

#[tokio::test]
async fn calls_join_again_through_the_new_shards() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 2)),
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 3)),
    );
    let voice = Arc::new(VoiceNotes::default());
    let token = Token::new("abc.def").unwrap();
    let client = Client::builder(token.clone())
        .voice_connector(Arc::clone(&voice) as Arc<dyn VoiceConnector>)
        .build()
        .unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter): (Http, _) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, Arc::new(RealClock::new()))
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .run_with_http(http, async {
                    let _ = stopped.await;
                })
                .await
        }
    });
    let mut old = connect(&gateway, 2, 2).await;
    for shard in &mut old {
        shard.ready("old", "").await.unwrap();
    }
    assert_eq!(
        voice.take(2).await,
        ["new session of 0 with the call", "new session of 1"]
    );

    // The shard that needs more shards waits for them; its calls go on.
    old[1].close(4011, "Sharding required").await.unwrap();
    assert_eq!(voice.take(1).await, ["Offline 1"]);
    let mut new = connect(&gateway, 3, 3).await;
    let server = |token: &str| {
        format!(r#"{{"token": "{token}", "guild_id": "{VOICE_GUILD}", "endpoint": "e"}}"#)
    };
    new[0].ready("new-0", "").await.unwrap();
    new[1].ready("new-1", "").await.unwrap();
    // The new shards are not heard while the old ones serve.
    new[1]
        .dispatch("VOICE_SERVER_UPDATE", &server("early"))
        .await
        .unwrap();
    // Time for the shard to read it; it has nothing to say to that.
    let answer = timeout(Duration::from_millis(500), new[1].recv()).await;
    assert!(answer.is_err(), "{answer:?}");
    old[0]
        .dispatch("VOICE_SERVER_UPDATE", &server("old"))
        .await
        .unwrap();
    assert_eq!(voice.take(1).await, ["server old"]);

    // Once they serve, every call joins again, on its new shard.
    new[2].ready("new-2", "").await.unwrap();
    assert_eq!(
        voice.take(3).await,
        [
            "new session of 0",
            "new session of 1 with the call",
            "new session of 2"
        ]
    );
    let join = timeout(LIMIT, new[1].expect_op(4)).await.unwrap().unwrap();
    let join: serde_json::Value = serde_json::from_str(&join).unwrap();
    assert_eq!(join["d"]["guild_id"], VOICE_GUILD.to_string());
    new[1]
        .dispatch("VOICE_SERVER_UPDATE", &server("new"))
        .await
        .unwrap();
    assert_eq!(voice.take(1).await, ["server new"]);

    let _ = stop.send(());
    timeout(LIMIT, running)
        .await
        .unwrap()
        .unwrap()
        .expect("a clean shutdown");
    // The old shards closed without a word.
    assert!(voice.heard.lock().unwrap().is_empty());
}
