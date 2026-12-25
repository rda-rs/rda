//! The gateway proxy resharding through the generation record in Redis,
//! against a fake gateway, a minimal `GET /gateway/bot` server and a real
//! Redis server. Runs only when `RDA_TEST_REDIS_URL` is set.

// The polling waits run on real time, like the fake gateway.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rda_base::metrics::{GATEWAY_RESHARDS_TOTAL, GATEWAY_SHARD_GENERATION};
use rda_base::time::Wall;
use rda_gateway::shard::command::BotPresence;
use rda_gateway::source::command::ShardCommand;
use rda_redis::RedisStore;
use rda_redis::broker::RedisBroker;
use rda_store::generation::{GenerationRecord, GenerationStore};
use rda_store::session::SessionStore;
use rda_test::gateway::{Connection, FakeGateway};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::time::timeout;

use super::Stopped;
use super::config::Shards;
use super::tests::{Proxy, cleanup, config, consume, message, prefix, redis_url, start};

const LIMIT: Duration = Duration::from_secs(60);

/// Serves `GET /gateway/bot` (and answers every other request the same
/// way), recommending the shard count in `shards`.
async fn discord(gateway_url: String, shards: Arc<AtomicU32>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (gateway_url, shards) = (gateway_url.clone(), Arc::clone(&shards));
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut buffer = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => request.extend_from_slice(&buffer[..read]),
                    }
                }
                // discord: discord-api-docs developers/events/gateway.mdx,
                // "Get Gateway Bot": url, shards, session_start_limit.
                let body = format!(
                    r#"{{"url": "{gateway_url}", "shards": {}, "session_start_limit":
                        {{"total": 1000, "remaining": 999, "reset_after": 3600000,
                          "max_concurrency": 1}}}}"#,
                    shards.load(Ordering::SeqCst)
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: \
                     {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    url
}

/// Accepts `count` connections and greets each with HELLO before reading
/// any IDENTIFY (the identify queue lets them identify 5 s apart); returns
/// them with their `[shard, total]`, sorted by shard.
async fn identified(gateway: &FakeGateway, count: usize) -> Vec<(Connection, u32, u32)> {
    let connected = identified_with(gateway, count).await;
    connected
        .into_iter()
        .map(|(connection, number, total, _)| (connection, number, total))
        .collect()
}

/// [`identified`], with the status each shard identified with (empty for
/// none).
async fn identified_with(
    gateway: &FakeGateway,
    count: usize,
) -> Vec<(Connection, u32, u32, String)> {
    let mut accepted = Vec::new();
    for _ in 0..count {
        let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
        connection.hello(45_000).await.unwrap();
        accepted.push(connection);
    }
    let mut connected = Vec::new();
    for mut connection in accepted {
        let identify = timeout(LIMIT, connection.expect_op(2))
            .await
            .expect("the shard identifies")
            .unwrap();
        let identify: serde_json::Value = serde_json::from_str(&identify).unwrap();
        let shard = &identify["d"]["shard"];
        let number = u32::try_from(shard[0].as_u64().unwrap()).unwrap();
        let total = u32::try_from(shard[1].as_u64().unwrap()).unwrap();
        let status = identify["d"]["presence"]["status"].as_str();
        connected.push((
            connection,
            number,
            total,
            status.unwrap_or_default().to_owned(),
        ));
    }
    connected.sort_by_key(|(_, number, ..)| *number);
    connected
}

/// Waits until `check` holds.
async fn eventually(what: &str, check: impl Fn() -> bool) {
    timeout(LIMIT, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

/// Stops `proxy`, checking that it ends cleanly.
async fn stop(proxy: Proxy) {
    proxy.stop.send(()).unwrap();
    let stopped = timeout(LIMIT, proxy.running).await.unwrap().unwrap();
    assert!(matches!(stopped, Stopped::Clean), "{stopped:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_4011_reshards_and_a_restart_resumes_the_new_generation() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-reshard");
    let gateway = FakeGateway::start().await.unwrap();
    let shards = Arc::new(AtomicU32::new(1));
    let upstream = discord(gateway.url().to_owned(), Arc::clone(&shards)).await;
    let settings = || {
        let mut settings = config(&url, &prefix, &gateway);
        settings.gateway_url = None;
        settings.upstream = upstream.clone();
        settings.shards = Some(Shards {
            start: 0,
            end: 1,
            total: 1,
        });
        settings
    };
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let (mut events, consuming) = consume(RedisBroker::new(store.clone()).partitions(4));

    let proxy = start(settings());
    let mut old = identified(&gateway, 1).await;
    old[0].0.ready("old-0", "").await.unwrap();
    let (t, _, session) = timeout(LIMIT, events.recv()).await.unwrap().unwrap();
    assert_eq!((t.as_str(), session.as_str()), ("READY", "old-0"));

    // Discord wants two shards: the proxy asks for generation 1 and
    // starts its share of it, held.
    shards.store(2, Ordering::SeqCst);
    old[0].0.close(4011, "Sharding required").await.unwrap();
    let mut new = identified(&gateway, 2).await;
    assert_eq!(
        new.iter().map(|(_, n, t)| (*n, *t)).collect::<Vec<_>>(),
        [(0, 2), (1, 2)]
    );
    new[0].0.ready("new-0", "").await.unwrap();
    // Held: neither READY nor the events of a new shard are published.
    new[0]
        .0
        .dispatch("MESSAGE_CREATE", &message(9, 30))
        .await
        .unwrap();
    new[1].0.ready("new-1", "").await.unwrap();
    eventually("the proxy cut over", || {
        proxy.stats.metrics.value(GATEWAY_SHARD_GENERATION, &[]) == Some(1.0)
    })
    .await;
    let generations = GenerationStore::new(Arc::new(store.clone()));
    assert_eq!(
        generations.load(1).await.unwrap(),
        GenerationRecord::new(1, 2)
    );
    assert_eq!(
        proxy
            .stats
            .metrics
            .value(GATEWAY_RESHARDS_TOTAL, &["requested"]),
        Some(1.0)
    );
    // The new shards publish now.
    new[1]
        .0
        .dispatch("MESSAGE_CREATE", &message(10, 31))
        .await
        .unwrap();
    let (t, seq, session) = timeout(LIMIT, events.recv()).await.unwrap().unwrap();
    assert_eq!(
        (t.as_str(), seq, session.as_str()),
        ("MESSAGE_CREATE", 2, "new-1")
    );
    assert!(events.try_recv().is_err(), "nothing withheld was published");

    // Stopped: the new generation's sessions are saved in generation 1.
    stop(proxy).await;
    for (connection, ..) in &mut new {
        assert_eq!(
            timeout(LIMIT, connection.expect_close())
                .await
                .unwrap()
                .unwrap(),
            Some(4000)
        );
    }
    let sessions = SessionStore::new(Arc::new(store.clone()), Arc::new(store.clone()));
    for shard in 0..2 {
        assert!(
            sessions
                .clone()
                .generation(1)
                .load(shard)
                .await
                .unwrap()
                .is_some(),
            "shard {shard} of generation 1 was saved"
        );
    }
    assert!(sessions.load(0).await.unwrap().is_none());

    // The next start, with the old settings, runs generation 1 and
    // resumes its sessions.
    let proxy = start(settings());
    let mut resumed = Vec::new();
    let mut connections = Vec::new();
    for _ in 0..2 {
        let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
        connection.hello(45_000).await.unwrap();
        let resume = timeout(LIMIT, connection.expect_op(6))
            .await
            .expect("the shard resumes")
            .unwrap();
        let resume: serde_json::Value = serde_json::from_str(&resume).unwrap();
        resumed.push(resume["d"]["session_id"].as_str().unwrap().to_owned());
        connections.push(connection);
    }
    resumed.sort();
    assert_eq!(resumed, ["new-0", "new-1"]);
    stop(proxy).await;
    consuming.cancel();
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_presence_stays_when_the_proxy_reshards() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-reshard-presence");
    let gateway = FakeGateway::start().await.unwrap();
    let shards = Arc::new(AtomicU32::new(1));
    let mut settings = config(&url, &prefix, &gateway);
    settings.gateway_url = None;
    settings.upstream = discord(gateway.url().to_owned(), Arc::clone(&shards)).await;
    settings.shards = Some(Shards {
        start: 0,
        end: 1,
        total: 1,
    });
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store.clone()).partitions(4);
    // As a worker sends it, which knows the announced shard count.
    let set = async |presence: BotPresence, at: i64| {
        let payload = presence.payload().unwrap();
        let command = ShardCommand::new(0, payload, Wall::from_unix_millis(at)).unwrap();
        broker.send_command(&command).await.unwrap();
    };

    let proxy = start(settings);
    let mut old = identified(&gateway, 1).await;
    old[0].0.ready("old-0", "").await.unwrap();
    timeout(LIMIT, async {
        while broker.shard_count().await.unwrap() != Some(1) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    set(BotPresence::dnd(), 1_000).await;

    shards.store(2, Ordering::SeqCst);
    old[0].0.close(4011, "Sharding required").await.unwrap();
    let mut new = identified_with(&gateway, 2).await;
    assert_eq!(
        new.iter()
            .map(|(_, number, _, status)| (*number, status.as_str()))
            .collect::<Vec<_>>(),
        [(0, "dnd"), (1, "dnd")],
        "the added shard too"
    );
    // Set while the new shards connect: both send it once they serve.
    set(BotPresence::idle(), 2_000).await;
    new[0].0.ready("new-0", "").await.unwrap();
    new[1].0.ready("new-1", "").await.unwrap();
    for (connection, ..) in &mut new {
        let sent = timeout(LIMIT, connection.expect_op(3))
            .await
            .expect("the shard sends the presence")
            .unwrap();
        assert!(sent.contains(r#""idle""#), "{sent}");
    }
    // Kept for the next start.
    let kept = broker.last_presence(1).await.unwrap().unwrap();
    assert_eq!(kept.sent_at, Wall::from_unix_millis(2_000));

    stop(proxy).await;
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generation_given_up_leaves_the_serving_shards_running() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-reshard-abandoned");
    let gateway = FakeGateway::start().await.unwrap();
    let shards = Arc::new(AtomicU32::new(1));
    let mut settings = config(&url, &prefix, &gateway);
    settings.gateway_url = None;
    settings.upstream = discord(gateway.url().to_owned(), shards).await;
    settings.shards = Some(Shards {
        start: 0,
        end: 1,
        total: 1,
    });
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let (mut events, consuming) = consume(RedisBroker::new(store.clone()).partitions(4));

    let proxy = start(settings);
    let mut old = identified(&gateway, 1).await;
    old[0].0.ready("old-0", "").await.unwrap();
    let (t, ..) = timeout(LIMIT, events.recv()).await.unwrap().unwrap();
    assert_eq!(t, "READY");

    // Another process asks for a new generation, and it is given up while
    // this proxy's share of it connects.
    let generations = GenerationStore::new(Arc::new(store.clone()));
    let seen = GenerationRecord::new(0, 1);
    let lead = Duration::from_secs(600);
    assert!(generations.request(&seen, 2, lead).await.unwrap().changed);
    let mut new = identified(&gateway, 2).await;
    assert!(generations.abort(1).await.unwrap().changed);
    for (connection, ..) in &mut new {
        let _ = timeout(LIMIT, connection.expect_close()).await.unwrap();
    }

    old[0]
        .0
        .dispatch("MESSAGE_CREATE", &message(9, 30))
        .await
        .unwrap();
    let (t, _, session) = timeout(LIMIT, events.recv()).await.unwrap().unwrap();
    assert_eq!((t.as_str(), session.as_str()), ("MESSAGE_CREATE", "old-0"));
    assert_eq!(
        proxy
            .stats
            .metrics
            .value(GATEWAY_RESHARDS_TOTAL, &["aborted"]),
        Some(1.0)
    );
    stop(proxy).await;
    consuming.cancel();
    cleanup(&url, &prefix).await;
}
