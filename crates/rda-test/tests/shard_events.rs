//! The events about the bot's own connection (`ShardConnected`,
//! `ShardResumed`, `ShardDisconnected`, `SessionInvalidated`,
//! `AllShardsReady`), the bot being added to a server (`GuildJoined`), and
//! events that arrive again after a restart (`EventCtx::is_replay`,
//! `dedup_key` and `once`).

#![cfg(feature = "gateway")]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda::client::Client;
use rda::event::{
    AllShardsReady, EventCtx, GuildCreate, GuildJoined, MessageCreate, SessionInvalidated,
    ShardConnected, ShardDisconnected, ShardResumed,
};
use rda::store::Store;
use rda_base::time::Clock;
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::client::{TestClient, TestGuild};
use rda_test::gateway::{Connection, FakeGateway};
use support::{LIMIT, Running, accept, connected};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// The next thing a handler reported.
async fn next<T>(events: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(LIMIT, events.recv())
        .await
        .expect("a handler runs")
        .expect("the bot is running")
}

/// The next connection of the shard, up to the opcode it starts with.
async fn reconnect(gateway: &FakeGateway, op: u8) -> Connection {
    let mut connection = timeout(LIMIT, accept(gateway)).await.unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(op))
        .await
        .unwrap()
        .unwrap();
    connection
}

#[tokio::test]
async fn a_shard_tells_how_its_connection_is_doing() {
    let (tell, mut told) = mpsc::unbounded_channel::<String>();
    macro_rules! report {
        ($event:ty) => {{
            let tell = tell.clone();
            move |event: $event, ctx: EventCtx| {
                assert!(ctx.dedup_key().is_some() || !ctx.is_replay());
                let _ = tell.send(format!("{event:?}"));
                async { Ok(()) }
            }
        }};
    }
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(report!(ShardConnected))
        .on(report!(ShardResumed))
        .on(report!(ShardDisconnected))
        .on(report!(SessionInvalidated))
        .on(report!(AllShardsReady))
        .build()
        .unwrap();
    let mut stream = client.events::<ShardDisconnected>();
    let mut bot = connected(&client).await;
    assert_eq!(next(&mut told).await, "ShardConnected { shard: 0 }");
    assert_eq!(next(&mut told).await, "AllShardsReady { shards: 1 }");

    // Discord asks for a new connection; the first attempt fails.
    bot.connection.request_reconnect().await.unwrap();
    let mut failing = reconnect(&bot.gateway, 6).await;
    failing.close(4000, "try again").await.unwrap();
    let mut resumed = reconnect(&bot.gateway, 6).await;
    // The session goes on after its READY (1).
    resumed.set_seq(1);
    resumed.dispatch("RESUMED", "{}").await.unwrap();
    assert_eq!(
        next(&mut told).await,
        "ShardDisconnected { shard: 0, code: None, will_reconnect: true }"
    );
    assert_eq!(
        next(&mut told).await,
        "ShardResumed { shard: 0 }",
        "the failed attempt is no second loss"
    );

    // The connection breaks, and Discord refuses to resume the session.
    resumed.close(4000, "gone").await.unwrap();
    let mut refused = reconnect(&bot.gateway, 6).await;
    refused.invalid_session(false).await.unwrap();
    let mut new = reconnect(&bot.gateway, 2).await;
    new.ready("session-2", bot.gateway.url()).await.unwrap();
    assert_eq!(
        next(&mut told).await,
        "ShardDisconnected { shard: 0, code: Some(4000), will_reconnect: true }"
    );
    assert_eq!(next(&mut told).await, "SessionInvalidated { shard: 0 }");
    assert_eq!(next(&mut told).await, "ShardConnected { shard: 0 }");

    // A stream gets them too, with the shard.
    let lost = timeout(LIMIT, stream.next()).await.unwrap().unwrap();
    assert_eq!((lost.shard, lost.code), (0, None));

    bot.connection = new;
    bot.stop_within(LIMIT).await;
    assert!(
        told.try_recv().is_err(),
        "every shard was ready once already, and a shutdown is no loss"
    );
}

#[tokio::test]
async fn only_a_new_server_is_a_joined_one() {
    let (tell, mut told) = mpsc::unbounded_channel();
    let created = Arc::new(AtomicUsize::new(0));
    let bot = TestClient::start_in([TestGuild::new(100)], |bot| {
        let counter = Arc::clone(&created);
        bot.on(move |joined: GuildJoined| {
            let _ = tell.send((joined.id.get(), joined.name.to_string()));
            async { Ok(()) }
        })
        .on(move |_: GuildCreate| {
            counter.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })
    })
    .await;
    assert!(told.try_recv().is_err(), "loaded at the start");

    bot.join(TestGuild::new(200).name("New")).await;
    assert_eq!(told.try_recv().unwrap(), (200, "New".to_owned()));
    // Back after an outage.
    let down = serde_json::json!({"id": "200", "unavailable": true});
    bot.dispatch("GUILD_DELETE", &down).await;
    bot.join(TestGuild::new(200)).await;
    assert!(told.try_recv().is_err());
    // Removed, and added again.
    let removed = serde_json::json!({"id": "200"});
    bot.dispatch("GUILD_DELETE", &removed).await;
    bot.join(TestGuild::new(200)).await;
    assert_eq!(told.try_recv().unwrap().0, 200);
    assert_eq!(created.load(Ordering::SeqCst), 4, "it comes every time");
    bot.stop().await;
}

fn message(id: u64, channel: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{channel}", "guild_id": "30", "type": 0, "content": "m{id}",
            "author": {{"id": "40", "username": "a", "discriminator": "0", "avatar": null, "global_name": null}},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
            "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
            "edited_timestamp": null, "flags": 0, "components": []}}"#
    )
}

/// What the handler of a message saw.
#[derive(Debug, PartialEq, Eq)]
struct Handled {
    id: u64,
    replay: bool,
    key: String,
    /// Whether the work inside `once` ran.
    ran: bool,
}

#[tokio::test]
async fn an_event_that_arrives_again_is_marked_and_its_work_done_once() {
    use rda::persist::Persistence;

    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Store::in_memory_with_clock(Arc::clone(&clock));
    let (tell, mut handled) = mpsc::unbounded_channel();
    let release = Arc::new(tokio::sync::Notify::new());
    let client = || {
        let (tell, release) = (tell.clone(), Arc::clone(&release));
        let builder = Client::builder(Token::new("test.token").unwrap())
            .on(move |message: MessageCreate, ctx: EventCtx| {
                let (tell, release) = (tell.clone(), Arc::clone(&release));
                async move {
                    let id = message.id.get();
                    let ran = ctx.once("count", async || Ok(id)).await?;
                    assert!(ran.is_none_or(|ran| ran == id));
                    let _ = tell.send(Handled {
                        id,
                        replay: ctx.is_replay(),
                        key: ctx.dedup_key().unwrap().to_string(),
                        ran: ran.is_some(),
                    });
                    if id == 3 {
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

    let mut bot = connected(&client()).await;
    // 3 runs until the shutdown, 5 waits behind it, and 4 is done.
    for (id, channel) in [(3, 20), (5, 20), (4, 21)] {
        bot.connection
            .dispatch("MESSAGE_CREATE", &message(id, channel))
            .await
            .unwrap();
    }
    let mut first = [next(&mut handled).await, next(&mut handled).await];
    first.sort_by_key(|handled| handled.id);
    let [three, four] = first;
    assert_eq!((three.id, three.replay, three.ran), (3, false, true));
    assert_eq!((four.id, four.replay, four.ran), (4, false, true));
    assert_ne!(three.key, four.key);
    let Running {
        mut connection,
        running,
        stop,
        gateway,
        ..
    } = bot;
    stop.send(()).unwrap();
    timeout(LIMIT, connection.expect_close())
        .await
        .unwrap()
        .unwrap();
    clock.sleep(Duration::from_millis(200)).await;
    release.notify_one();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));

    // The next process resumes after 3, the last one with nothing
    // unfinished before it.
    let mut bot = support::start(&client(), gateway).await;
    bot.connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, bot.connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(resume.contains(r#""seq":2"#), "{resume}");
    bot.connection.set_seq(2);
    // 6 arrived while no process was running.
    for (id, channel) in [(5, 20), (4, 21), (6, 22)] {
        bot.connection
            .dispatch("MESSAGE_CREATE", &message(id, channel))
            .await
            .unwrap();
    }
    bot.connection.dispatch("RESUMED", "{}").await.unwrap();
    let mut again = [
        next(&mut handled).await,
        next(&mut handled).await,
        next(&mut handled).await,
    ];
    again.sort_by_key(|handled| handled.id);
    let [done, waiting, new] = again;
    assert_eq!((done.id, done.replay, done.ran), (4, true, false));
    assert_eq!(done.key, four.key, "the same event, the same key");
    assert_eq!(
        (waiting.id, waiting.replay, waiting.ran),
        (5, true, true),
        "received before, but never handled"
    );
    assert_eq!((new.id, new.replay, new.ran), (6, false, true));
    bot.stop_within(LIMIT).await;
}

#[tokio::test]
async fn work_that_fails_runs_again_and_no_store_is_an_error() {
    let (tell, mut told) = mpsc::unbounded_channel();
    let with_store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let bot = TestClient::start(|bot| {
        bot.store(with_store)
            .on(move |_: MessageCreate, ctx: EventCtx| {
                let tell = tell.clone();
                async move {
                    let failed = ctx
                        .once("pay", async || {
                            Err::<(), _>(rda::error::Error::internal("the bank is closed"))
                        })
                        .await;
                    let paid = ctx.once("pay", async || Ok("paid")).await?;
                    let repeated = ctx.once("pay", async || Ok("paid")).await?;
                    let other = ctx.once("thank", async || Ok("thanked")).await?;
                    let _ = tell.send((failed.is_err(), paid, repeated, other));
                    Ok(())
                }
            })
    })
    .await;
    bot.say(100, 20, 7, "pay me").await;
    assert_eq!(
        told.try_recv().unwrap(),
        (true, Some("paid"), None, Some("thanked"))
    );
    bot.stop().await;

    let (tell, mut told) = mpsc::unbounded_channel();
    let bot = TestClient::start(|bot| {
        bot.on(move |_: MessageCreate, ctx: EventCtx| {
            let tell = tell.clone();
            async move {
                let result = ctx.once("pay", async || Ok(())).await;
                let _ = tell.send(result.map_err(|error| error.to_string()));
                Ok(())
            }
        })
    })
    .await;
    bot.say(100, 20, 7, "pay me").await;
    let error = told.try_recv().unwrap().unwrap_err();
    assert!(error.contains("needs a store"), "{error}");
    bot.stop().await;
}
