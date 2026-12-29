//! Zero-downtime deploys: a client stopped and started again resumes its
//! gateway session and receives the events it missed exactly once.

#![cfg(feature = "gateway")]

mod support;

use std::sync::Arc;

use rda::client::{Client, Sharding};
use rda::event::MessageCreate;
use rda::persist::Persistence;
use rda::store::Store;
use rda_base::time::Clock;
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::gateway::FakeGateway;
use support::{LIMIT, Running, start};
use tokio::sync::mpsc;
use tokio::time::timeout;

fn message(id: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "20", "guild_id": "30", "type": 0, "content": "m{id}",
            "author": {{"id": "40", "username": "a", "discriminator": "0", "avatar": null, "global_name": null}},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
            "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
            "edited_timestamp": null, "flags": 0, "components": []}}"#
    )
}

/// A client that reports the ID of every message it handles, persisting
/// its sessions in `store`.
fn client(store: &Store, seen: mpsc::UnboundedSender<u64>) -> Client {
    let builder = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(message.id.get());
                Ok(())
            }
        })
        .store(store.clone())
        .persist_sessions(Persistence::new());
    #[cfg(feature = "cache")]
    let builder = builder.without_cache();
    builder.build().unwrap()
}

async fn stop(running: Running) -> (FakeGateway, rda_test::gateway::Connection) {
    let Running {
        mut connection,
        running,
        stop,
        gateway,
        ..
    } = running;
    stop.send(()).unwrap();
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000),
        "the session is kept valid"
    );
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    (gateway, connection)
}

#[tokio::test]
async fn a_restarted_client_resumes_and_gets_the_missed_events_once() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(clock);
    let (seen, mut handled) = mpsc::unbounded_channel();

    let first = client(&store, seen.clone());
    let mut running = start(&first, FakeGateway::start().await.unwrap()).await;
    running.connection.hello(45_000).await.unwrap();
    timeout(LIMIT, running.connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    running
        .connection
        .ready("session-1", running.gateway.url())
        .await
        .unwrap();
    running
        .connection
        .dispatch("MESSAGE_CREATE", &message(2))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(2));
    let (gateway, _) = stop(running).await;

    // The next process: same store, new client.
    let second = client(&store, seen);
    let mut running = start(&second, gateway).await;
    running.connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, running.connection.expect_op(6))
        .await
        .expect("the client resumes instead of identifying")
        .unwrap();
    assert!(
        resume.contains(r#""session_id":"session-1""#) && resume.contains(r#""seq":2"#),
        "{resume}"
    );
    // Discord replays what happened while the bot was down.
    running.connection.set_seq(2);
    for id in [3, 4] {
        running
            .connection
            .dispatch("MESSAGE_CREATE", &message(id))
            .await
            .unwrap();
    }
    running.connection.dispatch("RESUMED", "{}").await.unwrap();
    // A live event after RESUMED: once it is handled, the shard has
    // read RESUMED too, so stopping cannot race the sequence number.
    running
        .connection
        .dispatch("MESSAGE_CREATE", &message(5))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(3));
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(4));
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(5));
    let (gateway, _) = stop(running).await;
    assert!(handled.try_recv().is_err(), "nothing twice");

    // The saved session was used once: a third start resumes after the
    // second run (RESUMED was 5, the live event 6).
    let third = client(&store, mpsc::unbounded_channel().0);
    let mut running = start(&third, gateway).await;
    running.connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, running.connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(resume.contains(r#""seq":6"#), "{resume}");
    running.stop.send(()).unwrap();
    let _ = timeout(LIMIT, running.running).await;
}

#[test]
fn persisting_sessions_needs_a_store() {
    let error = Client::builder(Token::new("test.token").unwrap())
        .persist_sessions(Persistence::new())
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("needs a store"), "{error}");
}

#[tokio::test]
async fn events_unfinished_at_shutdown_are_replayed_after_the_restart() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(Arc::clone(&clock));
    let (seen, mut handled) = mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let first = {
        let (seen, release) = (seen.clone(), Arc::clone(&release));
        let builder = Client::builder(Token::new("test.token").unwrap())
            .on(move |message: MessageCreate| {
                let (seen, release) = (seen.clone(), Arc::clone(&release));
                async move {
                    let _ = seen.send(message.id.get());
                    // Message 3 is still being handled when the deploy
                    // starts; message 4 waits behind it (same channel).
                    if message.id.get() == 3 {
                        release.notified().await;
                    }
                    Ok(())
                }
            })
            .store(store.clone())
            .persist_sessions(Persistence::new());
        #[cfg(feature = "cache")]
        let builder = builder.without_cache();
        builder.build().unwrap()
    };
    let mut running = start(&first, FakeGateway::start().await.unwrap()).await;
    running.connection.hello(45_000).await.unwrap();
    timeout(LIMIT, running.connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    running
        .connection
        .ready("session-1", running.gateway.url())
        .await
        .unwrap();
    for id in [3, 4] {
        running
            .connection
            .dispatch("MESSAGE_CREATE", &message(id))
            .await
            .unwrap();
    }
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(3));

    // Shut down while 3 runs and 4 is queued; 3 finishes during the drain.
    let Running {
        mut connection,
        running,
        stop: stopping,
        gateway,
        ..
    } = running;
    stopping.send(()).unwrap();
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000)
    );
    clock.sleep(std::time::Duration::from_millis(200)).await;
    release.notify_one();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    assert!(handled.try_recv().is_err(), "4 never ran");

    let second = client(&store, seen);
    let mut running = start(&second, gateway).await;
    running.connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, running.connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(
        resume.contains(r#""seq":2"#),
        "resumed from the finished message 3, not from 4: {resume}"
    );
    running.connection.set_seq(2);
    running
        .connection
        .dispatch("MESSAGE_CREATE", &message(4))
        .await
        .unwrap();
    running.connection.dispatch("RESUMED", "{}").await.unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(4));
    stop(running).await;
    assert!(handled.try_recv().is_err(), "nothing twice");
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn a_resumed_client_starts_with_the_cache_it_had() {
    use rda::event::ChannelCreate;
    use rda_model::id::{ChannelId, GuildId};

    const GUILD: u64 = 197_038_439_483_310_086;
    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    let channel = |id: u64| {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","name":"new","type":0,"position":5,"permission_overwrites":[],"flags":0}}"#
        )
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(clock);
    let build = |seen: mpsc::UnboundedSender<u64>| {
        Client::builder(Token::new("test.token").unwrap())
            .on(move |event: ChannelCreate| {
                let seen = seen.clone();
                async move {
                    if let rda_model::channel::Channel::Guild(channel) = &*event {
                        let _ = seen.send(channel.id.get());
                    }
                    Ok(())
                }
            })
            .store(store.clone())
            .persist_sessions(Persistence::new())
            .build()
            .unwrap()
    };
    let (seen, mut handled) = mpsc::unbounded_channel();
    let first = build(seen.clone());
    let mut running = start(&first, FakeGateway::start().await.unwrap()).await;
    running.connection.hello(45_000).await.unwrap();
    timeout(LIMIT, running.connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    running
        .connection
        .ready("session-1", running.gateway.url())
        .await
        .unwrap();
    running
        .connection
        .dispatch("GUILD_CREATE", FIXTURE)
        .await
        .unwrap();
    running
        .connection
        .dispatch("CHANNEL_CREATE", &channel(99))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(99));
    let (gateway, _) = stop(running).await;

    let second = build(seen);
    let cache = Arc::clone(second.cache().unwrap());
    let guild = GuildId::new(GUILD).unwrap();
    assert!(cache.guild(guild).is_none(), "empty before the start");
    let mut running = start(&second, gateway).await;
    running.connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, running.connection.expect_op(6))
        .await
        .expect("a client with a cache resumes when it has a snapshot")
        .unwrap();
    assert!(resume.contains(r#""seq":3"#), "{resume}");
    let structure = cache.guild(guild).expect("restored").structure();
    assert_eq!(structure.name(), "Discord Testers");
    assert!(structure.channel(ChannelId::new(99).unwrap()).is_some());

    // A replayed event applies on top of the restored cache.
    running.connection.set_seq(3);
    running
        .connection
        .dispatch("CHANNEL_CREATE", &channel(100))
        .await
        .unwrap();
    running.connection.dispatch("RESUMED", "{}").await.unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(100));
    let structure = cache.guild(guild).unwrap().structure();
    assert!(structure.channel(ChannelId::new(100).unwrap()).is_some());
    stop(running).await;
    assert!(handled.try_recv().is_err(), "nothing twice");
}

/// A client like [`client`] whose session leases last one second, so a
/// stolen lease is noticed within a fraction of it.
fn short_lease_client(store: &Store, seen: mpsc::UnboundedSender<u64>) -> Client {
    let builder = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(message.id.get());
                Ok(())
            }
        })
        .store(store.clone())
        .persist_sessions(Persistence::new().lease_ttl(std::time::Duration::from_secs(1)));
    #[cfg(feature = "cache")]
    let builder = builder.without_cache();
    builder.build().unwrap()
}

/// Takes shard 0's session lease away from its holder and gives it to
/// another owner, as if another process had taken the shard over.
async fn steal_lease(store: &Store) -> rda_store::Lease {
    use rda_store::session::SessionStore;

    let key = SessionStore::lease_key(0);
    let leases = store.leases();
    let held = leases
        .current(&key)
        .await
        .unwrap()
        .expect("the client holds it");
    leases.release(&held).await.unwrap();
    leases
        .acquire(&key, "another-process", std::time::Duration::from_secs(60))
        .await
        .unwrap()
        .expect("free after the release")
}

async fn saved_session(store: &Store) -> Option<rda_store::session::SessionRecord> {
    rda_store::session::SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases()))
        .load(0)
        .await
        .unwrap()
}

/// Connects `running`'s first connection and lets it reach READY, then
/// waits until message 2 was handled (reported on `handled`), so the
/// session is one the shard would save.
async fn ready(running: &mut Running, session: &str, handled: &mut mpsc::UnboundedReceiver<u64>) {
    running.connection.hello(45_000).await.unwrap();
    timeout(LIMIT, running.connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    running
        .connection
        .ready(session, running.gateway.url())
        .await
        .unwrap();
    running
        .connection
        .dispatch("MESSAGE_CREATE", &message(2))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(2));
}

#[tokio::test]
async fn a_shard_whose_lease_was_taken_stops_and_saves_nothing() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(clock);
    let (seen, mut handled) = mpsc::unbounded_channel();
    let client = short_lease_client(&store, seen);
    let mut running = start(&client, FakeGateway::start().await.unwrap()).await;
    ready(&mut running, "session-1", &mut handled).await;

    let _intruder = steal_lease(&store).await;
    assert_eq!(
        timeout(LIMIT, running.connection.expect_close())
            .await
            .expect("the shard stops")
            .unwrap(),
        Some(1000),
        "the session is ended, so nobody can resume it"
    );
    // The other process holds the lease: the shard stays stopped.
    assert!(
        timeout(std::time::Duration::from_secs(2), running.gateway.accept())
            .await
            .is_err(),
        "no new connection while another process holds the shard"
    );

    let Running {
        running: task,
        stop,
        ..
    } = running;
    stop.send(()).unwrap();
    let result = timeout(LIMIT, task).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    assert_eq!(
        saved_session(&store).await,
        None,
        "no session is saved under a lost lease"
    );
}

#[tokio::test]
async fn a_stopped_shard_starts_anew_once_its_lease_is_free_again() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(clock);
    let (seen, mut handled) = mpsc::unbounded_channel();
    let client = short_lease_client(&store, seen);
    let mut running = start(&client, FakeGateway::start().await.unwrap()).await;
    ready(&mut running, "session-1", &mut handled).await;

    let intruder = steal_lease(&store).await;
    assert_eq!(
        timeout(LIMIT, running.connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(1000)
    );
    // The other process saves its session as it stops.
    let sessions =
        rda_store::session::SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases()));
    let mut theirs = rda_store::session::SessionRecord::new("their-session", 0, 1);
    sessions
        .save(&mut theirs, &intruder, std::time::Duration::from_secs(60))
        .await
        .unwrap();
    store.leases().release(&intruder).await.unwrap();
    let mut connection = timeout(LIMIT, running.gateway.accept())
        .await
        .expect("the shard starts again")
        .unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .expect("with a new session")
        .unwrap();
    assert_eq!(
        saved_session(&store).await,
        None,
        "the other process's session is removed, not resumed"
    );
    connection
        .ready("session-2", running.gateway.url())
        .await
        .unwrap();
    connection
        .dispatch("MESSAGE_CREATE", &message(7))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(7));

    // It holds the lease again: its session is saved at shutdown.
    running.connection = connection;
    stop(running).await;
    let record = saved_session(&store).await.expect("saved");
    assert_eq!(&*record.session_id, "session-2");
}

/// Makes `GET /gateway/bot` recommend `shards` shards from now on.
fn recommend(running: &Running, shards: u32) {
    running.discord.respond_always(
        rda_http::route::Method::Get,
        "/gateway/bot",
        rda_test::mock::MockResponse::json(
            200,
            format!(
                r#"{{"url": "{}", "shards": {shards}, "session_start_limit":
                    {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 16}}}}"#,
                running.gateway.url()
            ),
        ),
    );
}

/// Accepts `count` shard connections and answers with HELLO; returns them
/// by shard number with their IDENTIFY or RESUME (`op`).
async fn shards(
    gateway: &FakeGateway,
    mut accepted: Vec<rda_test::gateway::Connection>,
    count: usize,
    op: u8,
) -> Vec<(rda_test::gateway::Connection, serde_json::Value)> {
    while accepted.len() < count {
        accepted.push(
            timeout(LIMIT, support::accept(gateway))
                .await
                .expect("a shard connects"),
        );
    }
    // All greeted first: the shards may have to identify one after another.
    for connection in &mut accepted {
        connection.hello(45_000).await.unwrap();
    }
    let mut shards = Vec::new();
    for mut connection in accepted {
        let first = timeout(LIMIT, connection.expect_op(op))
            .await
            .expect("the shard starts its session")
            .unwrap();
        let first: serde_json::Value = serde_json::from_str(&first).unwrap();
        shards.push((connection, first));
    }
    shards.sort_by_key(|(_, first)| {
        let data = &first["d"];
        (
            data["shard"][0].as_u64(),
            data["session_id"].as_str().map(str::to_owned),
        )
    });
    shards
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn automatic_sharding_reshards_with_persisted_sessions_and_a_restart_resumes_the_new_shards()
{
    use rda::event::ChannelCreate;
    use rda::metrics::GATEWAY_SHARD_GENERATION;
    use rda_model::id::{ChannelId, GuildId};

    // In shard 0 of 2, then in shard 2 of 3.
    const GUILD: u64 = 197_038_439_483_310_086;
    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    let guild_shard = |total: u64| usize::try_from((GUILD >> 22) % total).unwrap();
    let channel = |id: u64| {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","name":"new","type":0,"position":5,"permission_overwrites":[],"flags":0}}"#
        )
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(clock);
    let build = |seen: mpsc::UnboundedSender<u64>| {
        Client::builder(Token::new("test.token").unwrap())
            .on(move |event: ChannelCreate| {
                let seen = seen.clone();
                async move {
                    if let rda_model::channel::Channel::Guild(channel) = &*event {
                        let _ = seen.send(channel.id.get());
                    }
                    Ok(())
                }
            })
            .store(store.clone())
            .persist_sessions(Persistence::new())
            .build()
            .unwrap()
    };
    let (seen, mut handled) = mpsc::unbounded_channel();
    let first = build(seen.clone());
    let mut running = start(&first, FakeGateway::start().await.unwrap()).await;
    running.connection.hello(45_000).await.unwrap();
    timeout(LIMIT, running.connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    running
        .connection
        .ready("one-0", running.gateway.url())
        .await
        .unwrap();

    // The bot has grown: Discord wants two shards.
    recommend(&running, 2);
    running
        .connection
        .close(4011, "Sharding required")
        .await
        .unwrap();
    let mut two = shards(&running.gateway, Vec::new(), 2, 2).await;
    for (number, (connection, identify)) in two.iter_mut().enumerate() {
        assert_eq!(identify["d"]["shard"], serde_json::json!([number, 2]));
        connection
            .ready(&format!("two-{number}"), running.gateway.url())
            .await
            .unwrap();
    }
    let (connection, _) = &mut two[guild_shard(2)];
    connection.dispatch("GUILD_CREATE", FIXTURE).await.unwrap();
    connection
        .dispatch("CHANNEL_CREATE", &channel(99))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(99));
    timeout(LIMIT, async {
        while first.metrics().value(GATEWAY_SHARD_GENERATION, &[]) != Some(1.0) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the client cuts over to the new shards");

    // A deploy: the sessions of the new shards are saved and resumed.
    let Running {
        running: task,
        stop: stopping,
        gateway,
        ..
    } = running;
    stopping.send(()).unwrap();
    for (connection, _) in &mut two {
        let code = timeout(LIMIT, connection.expect_close()).await.unwrap();
        assert_eq!(code.unwrap(), Some(4000), "the session is kept valid");
    }
    let result = timeout(LIMIT, task).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));

    let second = build(seen);
    let running = support::start_sharded(&second, gateway, 2).await;
    let cache = Arc::clone(second.cache().unwrap());
    let Running {
        connection,
        running: task,
        stop: stopping,
        gateway,
        discord,
    } = running;
    let mut two = shards(&gateway, vec![connection], 2, 6).await;
    for (number, (connection, resume)) in two.iter_mut().enumerate() {
        assert_eq!(resume["d"]["session_id"], format!("two-{number}"));
        connection.set_seq(resume["d"]["seq"].as_u64().unwrap());
        connection.dispatch("RESUMED", "{}").await.unwrap();
    }
    let guild = GuildId::new(GUILD).unwrap();
    let structure = cache.guild(guild).expect("restored").structure();
    assert!(structure.channel(ChannelId::new(99).unwrap()).is_some());

    // It grows again: the cache takes the events of the third generation
    // for newer ones than those of the resumed sessions.
    let mut running = Running {
        connection: two.remove(0).0,
        running: task,
        stop: stopping,
        gateway,
        discord,
    };
    recommend(&running, 3);
    running
        .connection
        .close(4011, "Sharding required")
        .await
        .unwrap();
    let mut three = shards(&running.gateway, Vec::new(), 3, 2).await;
    for (number, (connection, _)) in three.iter_mut().enumerate() {
        connection
            .ready(&format!("three-{number}"), running.gateway.url())
            .await
            .unwrap();
    }
    let (connection, _) = &mut three[guild_shard(3)];
    connection.dispatch("GUILD_CREATE", FIXTURE).await.unwrap();
    connection
        .dispatch("CHANNEL_CREATE", &channel(101))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, handled.recv()).await.unwrap(), Some(101));
    let structure = cache.guild(guild).unwrap().structure();
    assert!(structure.channel(ChannelId::new(101).unwrap()).is_some());
    assert_eq!(
        timeout(LIMIT, two[0].0.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(1000),
        "the session of the replaced shard ends"
    );
    running.stop.send(()).unwrap();
    let result = timeout(LIMIT, running.running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
}

#[tokio::test]
async fn a_lease_lost_while_the_new_shards_connect_stops_the_client() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(clock);
    let (seen, mut handled) = mpsc::unbounded_channel();
    let client = short_lease_client(&store, seen);
    let mut running = start(&client, FakeGateway::start().await.unwrap()).await;
    ready(&mut running, "session-1", &mut handled).await;
    recommend(&running, 2);
    running
        .connection
        .close(4011, "Sharding required")
        .await
        .unwrap();
    let _two = shards(&running.gateway, Vec::new(), 2, 2).await;

    let _intruder = steal_lease(&store).await;
    let error = timeout(LIMIT, running.running)
        .await
        .expect("the client stops")
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code(), "sharding-required", "{error}");
    assert_eq!(error.culprit(), rda::error::Culprit::Infra, "{error}");
}

#[tokio::test]
async fn sharding_required_without_resharding_is_cured_by_a_restart() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .sharding(Sharding::new().without_resharding())
        .build()
        .unwrap();
    let mut running = support::connected(&client).await;
    running
        .connection
        .close(4011, "Sharding required")
        .await
        .unwrap();
    let error = timeout(LIMIT, running.running)
        .await
        .expect("the client stops")
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code(), "sharding-required", "{error}");
    // The next start reads the shard count again: not a configuration
    // error, for which `#[rda::main]` would tell systemd to give up.
    assert_eq!(error.culprit(), rda::error::Culprit::Infra, "{error}");
    assert_eq!(error.retry_class(), rda::error::RetryClass::Backoff);
}
