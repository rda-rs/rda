//! Resharding a bot whose shards run in two processes that share a Redis
//! store: close code 4011 on one process's shard makes both start their
//! part of a new shard generation, held until every new shard is
//! connected, and then cut over together. Runs only when
//! `RDA_TEST_REDIS_URL` names a Redis server.

#![cfg(feature = "gateway")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::client::Client;
use rda::config::ShardRange;
use rda::event::MessageDelete;
use rda::metrics::{GATEWAY_RESHARDS_TOTAL, GATEWAY_SHARD_GENERATION};
use rda::redis::RedisStore;
use rda::store::Store;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_store::generation::{GenerationRecord, GenerationStore};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(30);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;

/// One process of the bot.
struct Process {
    client: Client,
    task: JoinHandle<rda::Result>,
    stop: oneshot::Sender<()>,
    gateway: FakeGateway,
    discord: MockDiscord,
    seen: Arc<Mutex<Vec<u64>>>,
}

impl Process {
    /// Starts a client running `range`, with `store`, against a mock
    /// Discord recommending `total` shards with one identify bucket.
    async fn start(range: ShardRange, store: Store) -> Self {
        let gateway = FakeGateway::start().await.unwrap();
        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Get,
            "/applications/@me",
            MockResponse::json(200, APPLICATION),
        );
        let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
        let handled = Arc::clone(&seen);
        let process = Self {
            client: Client::builder(Token::new("test.token").unwrap())
                .store(store)
                .shards(range)
                .on(move |event: MessageDelete| {
                    let handled = Arc::clone(&handled);
                    async move {
                        handled.lock().unwrap().push(event.id.get());
                        Ok(())
                    }
                })
                .build()
                .unwrap(),
            task: tokio::spawn(async { Ok(()) }),
            stop: oneshot::channel().0,
            gateway,
            discord,
            seen,
        };
        process.recommend(range.total());
        process.run()
    }

    /// Makes `GET /gateway/bot` recommend `total` shards from now on.
    fn recommend(&self, total: u32) {
        // discord: topics/gateway.mdx, "Get Gateway Bot" response shape.
        let body = format!(
            r#"{{"url": "{}", "shards": {total}, "session_start_limit":
                {{"total": 1000, "remaining": 999, "reset_after": 3600000,
                  "max_concurrency": 1}}}}"#,
            self.gateway.url()
        );
        self.discord
            .respond_always(Method::Get, "/gateway/bot", MockResponse::json(200, body));
    }

    fn run(mut self) -> Self {
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(tracker.clone());
        let (http, _task) = Http::builder(Token::new("test.token").unwrap())
            .transport(self.discord.transport())
            .build(
                &runtime,
                Arc::new(TestClock::new(Wall::from_unix_millis(0))),
            )
            .unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let client = self.client.clone();
        self.task = tokio::spawn(async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        });
        self.stop = stop;
        self
    }

    /// Accepts `count` connections, says HELLO and reads each IDENTIFY;
    /// returns them with their `[shard, total]`, sorted by shard.
    ///
    /// Every connection is accepted (and greeted) before any IDENTIFY is
    /// awaited: the shards connect at once, but the shared identify queue
    /// lets them identify only 5 s apart, and a shard whose WebSocket
    /// handshake waits in the listener queue that long gives up its
    /// connect attempt.
    async fn connect(&self, count: usize) -> Vec<(Connection, u32, u32)> {
        let mut accepted = Vec::new();
        for _ in 0..count {
            let mut connection = timeout(LIMIT, self.gateway.accept())
                .await
                .expect("a shard connects")
                .unwrap();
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
            connected.push((connection, number, total));
        }
        connected.sort_by_key(|(_, number, _)| *number);
        connected
    }

    fn metric(&self, name: &str, labels: &[&str]) -> Option<f64> {
        self.client.metrics().value(name, labels)
    }

    async fn stop(self) -> rda::Result {
        let _ = self.stop.send(());
        timeout(LIMIT, self.task).await.unwrap().unwrap()
    }
}

fn deleted(id: u64) -> String {
    format!(r#"{{"id": "{id}", "channel_id": "20", "guild_id": "5"}}"#)
}

/// Waits until `seen` holds `count` events.
async fn wait_for(seen: &Mutex<Vec<u64>>, count: usize) {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while seen.lock().unwrap().len() < count {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {count} events, got {:?}", seen.lock().unwrap()));
}

/// Waits until `check` holds.
async fn eventually(what: &str, check: impl Fn() -> bool) {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while !check() {
            clock.sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

#[tokio::test]
async fn two_processes_reshard_together_without_losing_events() {
    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let prefix = format!(
        "rda-test:reshard:{}:{}:",
        std::process::id(),
        clock.wall().as_unix_millis()
    );
    let connect = || async {
        RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap()
    };
    let store = |redis: RedisStore| Store::from_redis(redis, Arc::clone(&clock));
    let one = Process::start(ShardRange::new(0, 1, 2).unwrap(), store(connect().await)).await;
    let mut old_one = one.connect(1).await;
    old_one[0].0.ready("old-0", "").await.unwrap();
    let two = Process::start(ShardRange::new(1, 2, 2).unwrap(), store(connect().await)).await;
    let mut old_two = two.connect(1).await;
    assert_eq!((old_two[0].1, old_two[0].2), (1, 2));
    old_two[0].0.ready("old-1", "").await.unwrap();

    // Discord wants three shards and closes the first process's shard.
    one.recommend(3);
    two.recommend(3);
    old_one[0].0.close(4011, "Sharding required").await.unwrap();

    // Each process starts its part of generation 1: shard 0 here, shards 1
    // and 2 there.
    let mut new_one = one.connect(1).await;
    assert_eq!((new_one[0].1, new_one[0].2), (0, 3));
    let mut new_two = two.connect(2).await;
    assert_eq!(
        new_two.iter().map(|(_, n, t)| (*n, *t)).collect::<Vec<_>>(),
        [(1, 3), (2, 3)]
    );
    new_one[0].0.ready("new-0", "").await.unwrap();
    new_two[0].0.ready("new-1", "").await.unwrap();
    // Until the cut-over, the old shard serves and the new ones are held.
    old_two[0]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(1))
        .await
        .unwrap();
    new_two[0]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(1))
        .await
        .unwrap();
    wait_for(&two.seen, 1).await;
    // Not every new shard is connected yet.
    let generations = GenerationStore::new(Arc::new(connect().await));
    let record = generations.load(2).await.unwrap();
    assert_eq!(record.generation, 0);
    new_two[1].0.ready("new-2", "").await.unwrap();

    // The last report cuts over; both processes follow.
    eventually("both processes cut over", || {
        one.metric(GATEWAY_SHARD_GENERATION, &[]) == Some(1.0)
            && two.metric(GATEWAY_SHARD_GENERATION, &[]) == Some(1.0)
    })
    .await;
    assert_eq!(
        generations.load(2).await.unwrap(),
        GenerationRecord::new(1, 3)
    );
    assert_eq!(
        one.metric(GATEWAY_RESHARDS_TOTAL, &["requested"]),
        Some(1.0)
    );
    assert_eq!(two.metric(GATEWAY_RESHARDS_TOTAL, &["requested"]), None);
    // The new shards serve; a copy the old shard still delivers within the
    // grace period is dropped in the same process.
    new_two[1]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(2))
        .await
        .unwrap();
    old_two[0]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(2))
        .await
        .unwrap();
    new_one[0]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(3))
        .await
        .unwrap();
    wait_for(&two.seen, 2).await;
    wait_for(&one.seen, 1).await;
    // After the grace period the old shard closes.
    let code = timeout(LIMIT, old_two[0].0.expect_close())
        .await
        .expect("the old shard closes")
        .unwrap();
    assert!(code.is_some());
    assert_eq!(*two.seen.lock().unwrap(), [1, 2], "each event once");
    assert_eq!(*one.seen.lock().unwrap(), [3]);

    assert!(one.stop().await.is_ok());
    assert!(two.stop().await.is_ok());
    delete_keys(&url, &prefix).await;
}

/// Deletes every key under `prefix` on the Redis server at `url`.
async fn delete_keys(url: &str, prefix: &str) {
    let client = redis::Client::open(url).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    if !keys.is_empty() {
        let _: u64 = redis::cmd("DEL")
            .arg(keys)
            .query_async(&mut connection)
            .await
            .unwrap();
    }
}
