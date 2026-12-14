//! End to end: a fake gateway, the gateway proxy, Redis Streams and two
//! `rda` worker clients. Runs only when `RDA_TEST_REDIS_URL` is set.

// The test polls conditions on the real clock.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::event::MessageCreate;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_redis::RedisStore;
use rda_redis::broker::{ConsumerStats, RedisBroker};
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::tests::{cleanup, config, message, prefix, redis_url, start};

const LIMIT: Duration = Duration::from_secs(60);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;

/// The message whose handler never finishes on the first worker.
const STUCK: u64 = 100;

/// A worker client: it reports `(worker, message ID)` for every message it
/// handles; worker 0 hangs on message [`STUCK`].
fn worker(
    index: usize,
    handled: mpsc::UnboundedSender<(usize, u64)>,
    source: rda_redis::broker::RedisConsumer,
) -> Client {
    Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate| {
            let handled = handled.clone();
            async move {
                let id = message.id.get();
                let _ = handled.send((index, id));
                if index == 0 && id == STUCK {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }
        })
        .without_cache()
        .source(source)
        .build()
        .unwrap()
}

/// Runs `client` with a mock Discord until `stop` fires.
async fn serve(client: Client, stop: oneshot::Receiver<()>) -> rda::Result {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    client
        .serve(http, tracker, async {
            let _ = stop.await;
        })
        .await
}

/// A consumer named `name`; partition `p` goes to the `p mod 2`-th of the
/// two workers, ordered by name.
fn consumer(
    broker: &RedisBroker,
    name: &str,
) -> (rda_redis::broker::RedisConsumer, Arc<ConsumerStats>) {
    let consumer = broker
        .consumer("bot")
        .name(name)
        .lease_ttl(Duration::from_secs(1))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    (consumer, stats)
}

async fn eventually(mut condition: impl FnMut() -> bool) {
    timeout(LIMIT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the condition holds in time");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_workers_handle_each_event_once_and_take_over_from_a_crashed_one() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("workers");
    let gateway = FakeGateway::start().await.unwrap();
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store).partitions(4);
    let (handled, mut seen) = mpsc::unbounded_channel();

    // Worker 0 runs on a runtime of its own, so the test can kill it
    // without letting it finish anything: a crash.
    let (first, first_stats) = consumer(&broker, "worker-0");
    let doomed = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (_never, never) = oneshot::channel();
    doomed.spawn(serve(worker(0, handled.clone(), first), never));
    let (second, second_stats) = consumer(&broker, "worker-1");
    let (stop_second, stopped) = oneshot::channel();
    let running = tokio::spawn(serve(worker(1, handled, second), stopped));
    eventually(|| first_stats.partitions() == 2 && second_stats.partitions() == 2).await;

    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    for id in 1..=40 {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 1000 + id % 9))
            .await
            .unwrap();
    }
    let mut by_message: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
    while by_message.len() < 40 {
        let (index, id) = timeout(LIMIT, seen.recv()).await.unwrap().unwrap();
        by_message.entry(id).or_default().push(index);
    }
    assert!(by_message.values().all(|workers| workers.len() == 1));
    let workers: Vec<usize> = by_message.values().map(|workers| workers[0]).collect();
    assert!(
        workers.contains(&0) && workers.contains(&1),
        "both workers handled events"
    );

    // A message for a guild of worker 0's partitions; worker 0 hangs on it
    // and dies.
    let guild = (2000..)
        .find(|guild| {
            let raw =
                format!(r#"{{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{{"guild_id":"{guild}"}}}}"#);
            broker.partition_of(0, raw.as_bytes()).is_multiple_of(2)
        })
        .unwrap();
    connection
        .dispatch("MESSAGE_CREATE", &message(STUCK, guild))
        .await
        .unwrap();
    let (index, id) = timeout(LIMIT, seen.recv()).await.unwrap().unwrap();
    assert_eq!((index, id), (0, STUCK), "worker 0 owns the guild");
    doomed.shutdown_background();

    // Worker 1 takes worker 0's partitions over and gets the event again.
    let (index, id) = timeout(LIMIT, seen.recv()).await.unwrap().unwrap();
    assert_eq!((index, id), (1, STUCK));
    eventually(|| second_stats.partitions() == 4).await;
    assert_eq!(second_stats.claimed(), 1, "only the unfinished event moved");

    proxy.stop.send(()).unwrap();
    let stopped = timeout(LIMIT, proxy.running).await.unwrap().unwrap();
    assert!(matches!(stopped, super::Stopped::Clean), "{stopped:?}");
    drop(connection);
    stop_second.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
    assert!(seen.try_recv().is_err(), "nothing twice");
    cleanup(&url, &prefix).await;
}

/// A worker client that only sends commands.
fn commander(source: rda_redis::broker::RedisConsumer) -> Client {
    Client::builder(Token::new("test.token").unwrap())
        .on(|_: MessageCreate| async { Ok(()) })
        .without_cache()
        .source(source)
        .build()
        .unwrap()
}

/// Sends `GET path` to the management server at `address` and returns the
/// status line and body.
async fn get(address: std::net::SocketAddr, path: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream
        .write_all(
            format!("GET {path} HTTP/1.1\r\nHost: proxy\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    response
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn workers_send_presence_and_member_requests_through_the_proxy() {
    use rda::members::MemberRequest;
    use rda_gateway::shard::command::{BotActivity, BotPresence};
    use rda_model::id::GuildId;

    let Some(url) = redis_url() else { return };
    let prefix = prefix("worker-commands");
    let gateway = FakeGateway::start().await.unwrap();
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store).partitions(4);

    let proxy = start(config(&url, &prefix, &gateway));
    let management = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = management.local_addr().unwrap();
    let connections = TaskTracker::new();
    tokio::spawn(crate::server::serve(
        management,
        Arc::new(super::GatewayManagement(Arc::clone(&proxy.stats))),
        64 * 1024,
        connections.clone(),
        connections.cancellation().child(),
        Arc::new(rda_rt::tokio::RealClock::new()),
    ));
    assert!(get(address, "/healthz").await.ends_with("ok\n"));
    assert!(get(address, "/readyz").await.starts_with("HTTP/1.1 503"));

    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    eventually(|| proxy.stats.is_ready()).await;
    let ready = get(address, "/readyz").await;
    assert!(
        ready.starts_with("HTTP/1.1 200") && ready.ends_with("ready\n"),
        "{ready}"
    );

    // Two workers; partition `p` belongs to worker `p mod 2`.
    let (first, first_stats) = consumer(&broker, "worker-0");
    let (second, second_stats) = consumer(&broker, "worker-1");
    let (first, second) = (commander(first), commander(second));
    let (stop_first, first_stopped) = oneshot::channel();
    let (stop_second, second_stopped) = oneshot::channel();
    let running = [
        tokio::spawn(serve(first.clone(), first_stopped)),
        tokio::spawn(serve(second.clone(), second_stopped)),
    ];
    eventually(|| first_stats.partitions() == 2 && second_stats.partitions() == 2).await;

    // The presence goes out on the shard once the worker knows the shard
    // count from the broker.
    let presence = BotPresence::online().activity(BotActivity::watching("the workers"));
    timeout(LIMIT, async {
        while first.set_presence(presence.clone()).await.is_err() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    let sent = timeout(LIMIT, connection.expect_op(3))
        .await
        .unwrap()
        .unwrap();
    assert!(sent.contains("the workers"), "{sent}");

    // Worker 1 asks for the members of a guild in worker 0's partitions;
    // the chunk still comes back to worker 1.
    let guild = (3000..)
        .find(|guild| {
            let raw =
                format!(r#"{{"op":0,"s":1,"t":"TYPING_START","d":{{"guild_id":"{guild}"}}}}"#);
            broker.partition_of(0, raw.as_bytes()).is_multiple_of(2)
        })
        .unwrap();
    let request = MemberRequest::users(
        GuildId::new(guild).unwrap(),
        [rda_model::id::UserId::new(40).unwrap()],
    );
    let asking = tokio::spawn({
        let second = second.clone();
        async move { second.request_members(request).await }
    });
    let sent = timeout(LIMIT, connection.expect_op(8))
        .await
        .unwrap()
        .unwrap();
    let sent: serde_json::Value = serde_json::from_str(&sent).unwrap();
    let nonce = sent["d"]["nonce"].as_str().unwrap().to_owned();
    assert_eq!(sent["d"]["guild_id"], guild.to_string());
    connection
        .dispatch(
            "GUILD_MEMBERS_CHUNK",
            &format!(
                r#"{{"guild_id": "{guild}", "members": [], "chunk_index": 0, "chunk_count": 1,
                    "nonce": "{nonce}"}}"#
            ),
        )
        .await
        .unwrap();
    let chunks = timeout(LIMIT, asking).await.unwrap().unwrap().unwrap();
    assert_eq!((chunks.nonce(), chunks.chunks().len()), (nonce.as_str(), 1));
    assert_eq!(
        proxy
            .stats
            .commands
            .sent
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    let metrics = get(address, "/metrics").await;
    assert!(
        metrics.contains("rda_proxy_gateway_commands_total{outcome=\"sent\"} 2"),
        "{metrics}"
    );

    proxy.stop.send(()).unwrap();
    let stopped = timeout(LIMIT, proxy.running).await.unwrap().unwrap();
    assert!(matches!(stopped, super::Stopped::Clean), "{stopped:?}");
    // The presence is kept for the shard's next IDENTIFY.
    assert!(broker.last_presence(0).await.unwrap().is_some());
    drop(connection);
    stop_first.send(()).unwrap();
    stop_second.send(()).unwrap();
    for running in running {
        let result = timeout(LIMIT, running).await.unwrap().unwrap();
        assert!(
            result.is_ok(),
            "{:?}",
            result.err().map(|error| error.to_string())
        );
    }
    connections.cancellation().cancel();
    cleanup(&url, &prefix).await;
}
