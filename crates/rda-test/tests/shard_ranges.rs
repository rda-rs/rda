//! Shards spread over several processes: clients that each run a shard
//! range and share one identify queue, against a mock Discord and fake
//! gateways.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::{Client, ClientBuilder, Sharding};
use rda::config::ShardRange;
use rda_base::time::{Clock, Mono, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_store::identify::{IdentifyQueue, MemoryIdentifyQueue};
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
const COMMANDS: &str = "/applications/{application_id}/commands";

/// One process of the bot: its client task, stop switch and fakes.
struct Process {
    client: Client,
    task: JoinHandle<rda::Result>,
    stop: oneshot::Sender<()>,
    gateway: FakeGateway,
    _discord: MockDiscord,
}

impl Process {
    async fn stop(self) -> rda::Result {
        let _ = self.stop.send(());
        timeout(LIMIT, self.task).await.unwrap().unwrap()
    }
}

fn builder() -> ClientBuilder {
    let builder = Client::builder(Token::new("test.token").unwrap());
    #[cfg(feature = "cache")]
    let builder = builder.without_cache();
    builder
}

/// Starts `client` against a mock Discord that reports `total` shards and
/// `max_concurrency`.
async fn start(client: Client, total: u32, max_concurrency: u32) -> Process {
    start_with_starts(client, total, max_concurrency, 999, 0).await
}

/// Like [`start`], with `remaining` session starts that reset in
/// `reset_after_ms`.
async fn start_with_starts(
    client: Client,
    total: u32,
    max_concurrency: u32,
    remaining: u32,
    reset_after_ms: u64,
) -> Process {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, COMMANDS, MockResponse::json(200, "[]"));
    // discord: developers/events/gateway.mdx, "Get Gateway Bot" response shape.
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": {total}, "session_start_limit":
            {{"total": 1000, "remaining": {remaining}, "reset_after": {reset_after_ms},
              "max_concurrency": {max_concurrency}}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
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
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    Process {
        client,
        task,
        stop,
        gateway,
        _discord: discord,
    }
}

/// Accepts `count` shard connections of `process`, answers HELLO and
/// waits for each IDENTIFY. Returns the connections, the shard number of
/// each identify, and when the last one arrived.
async fn identified(process: &Process, count: usize) -> (Vec<Connection>, Vec<u32>, Mono) {
    let clock = RealClock::new();
    let mut connections = Vec::new();
    for _ in 0..count {
        let mut connection = timeout(LIMIT, process.gateway.accept())
            .await
            .unwrap()
            .unwrap();
        connection.hello(45_000).await.unwrap();
        connections.push(connection);
    }
    let mut shards = Vec::new();
    for connection in &mut connections {
        let identify = timeout(LIMIT, connection.expect_op(2))
            .await
            .expect("the shard identifies")
            .unwrap();
        shards.push(shard_of(&identify));
    }
    shards.sort_unstable();
    (connections, shards, clock.mono())
}

/// The shard number in an IDENTIFY payload (`"shard":[number,total]`).
fn shard_of(identify: &str) -> u32 {
    let value: serde_json::Value = serde_json::from_str(identify).unwrap();
    let shard = &value["d"]["shard"];
    u32::try_from(shard[0].as_u64().unwrap()).unwrap()
}

/// Two processes run disjoint halves of four shards with two identify
/// buckets: the first identifies shards 0 and 1 (buckets 0 and 1) at once,
/// the second's shards 2 and 3 wait for the same buckets to open again.
async fn two_processes_share_the_pacing(
    first: ClientBuilder,
    second: ClientBuilder,
    queue: Option<Arc<dyn IdentifyQueue>>,
) {
    let part = |range| match &queue {
        Some(queue) => Sharding::range(range).identify_queue(Arc::clone(queue)),
        None => Sharding::range(range),
    };
    // Measured from before the first process starts: its identifies are
    // sent after this point, so the second process may identify no
    // earlier than five seconds later. The time the fake gateway reads the
    // first identifies would be later than when they were sent whenever
    // the machine is busy.
    let started = RealClock::new().mono();
    let one = start(
        first
            .sharding(part(ShardRange::new(0, 2, 4).unwrap()))
            .build()
            .unwrap(),
        4,
        2,
    )
    .await;
    let (_one_connections, shards, _) = identified(&one, 2).await;
    assert_eq!(shards, [0, 1], "the first process runs shards 0 and 1");
    let two = start(
        second
            .sharding(part(ShardRange::new(2, 4, 4).unwrap()))
            .build()
            .unwrap(),
        4,
        2,
    )
    .await;
    let (_two_connections, shards, two_at) = identified(&two, 2).await;
    assert_eq!(shards, [2, 3], "the second process runs shards 2 and 3");
    let waited = two_at.saturating_duration_since(started);
    // discord: developers/events/gateway.mdx, "Max Concurrency": one identify per
    // bucket every 5 seconds.
    assert!(
        waited >= Duration::from_millis(4500),
        "the shared buckets opened again after five seconds, not {waited:?}"
    );
    let health = two.client.health();
    assert_eq!(health.first_shard(), 2);
    assert_eq!(health.shards().len(), 2);
    assert!(one.stop().await.is_ok());
    assert!(two.stop().await.is_ok());
}

#[tokio::test]
async fn processes_with_shard_ranges_share_an_identify_queue() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    // One queue for both clients, as a Redis queue would be for two
    // processes.
    let queue: Arc<dyn IdentifyQueue> = Arc::new(MemoryIdentifyQueue::new(clock));
    two_processes_share_the_pacing(builder(), builder(), Some(queue)).await;
}

/// With a Redis store the clients pace through Redis without further
/// setup. Runs only when `RDA_TEST_REDIS_URL` names a Redis server.
#[tokio::test]
async fn processes_with_a_redis_store_share_the_identify_pacing() {
    use rda::redis::RedisStore;
    use rda::store::Store;

    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let prefix = format!(
        "rda-test:shards:{}:{}:",
        std::process::id(),
        clock.wall().as_unix_millis()
    );
    let store = || async {
        let redis = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        Store::from_redis(redis)
    };
    two_processes_share_the_pacing(
        builder().store(store().await),
        builder().store(store().await),
        None,
    )
    .await;
    delete_keys(&url, &prefix).await;
}

/// With a Redis store the processes share one session start count: a
/// process sees the starts of the others, not only its own. Runs only when
/// `RDA_TEST_REDIS_URL` names a Redis server.
#[tokio::test]
async fn processes_with_a_redis_store_share_the_session_start_count() {
    use rda::metrics::GATEWAY_SESSION_STARTS_REMAINING;
    use rda::redis::RedisStore;
    use rda::store::Store;

    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let prefix = format!(
        "rda-test:starts:{}:{}:",
        std::process::id(),
        clock.wall().as_unix_millis()
    );
    let store = || async {
        let redis = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        Store::from_redis(redis)
    };
    let remaining = |process: &Process| {
        process
            .client
            .metrics()
            .value(GATEWAY_SESSION_STARTS_REMAINING, &[])
    };
    let reaches = |process: &Process, value: f64| {
        let process = process.client.clone();
        async move {
            timeout(LIMIT, async {
                while process
                    .metrics()
                    .value(GATEWAY_SESSION_STARTS_REMAINING, &[])
                    != Some(value)
                {
                    RealClock::new().sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("expected {value} session starts left"));
        }
    };
    const HOUR_MS: u64 = 3_600_000;
    let one = start_with_starts(
        builder()
            .store(store().await)
            .sharding(ShardRange::new(0, 1, 2).unwrap())
            .build()
            .unwrap(),
        2,
        1,
        100,
        HOUR_MS,
    )
    .await;
    let (mut one_connections, _, _) = identified(&one, 1).await;
    reaches(&one, 99.0).await;
    // Discord has seen the first process's identify when the second starts.
    let two = start_with_starts(
        builder()
            .store(store().await)
            .sharding(ShardRange::new(1, 2, 2).unwrap())
            .build()
            .unwrap(),
        2,
        1,
        99,
        HOUR_MS,
    )
    .await;
    let (_two_connections, shards, _) = identified(&two, 1).await;
    assert_eq!(shards, [1]);
    reaches(&two, 98.0).await;
    // The first process's shard identifies again and counts the second
    // process's start as well: 97, not the 98 its own count would say.
    one_connections[0].invalid_session(false).await.unwrap();
    let (_again, shards, _) = identified(&one, 1).await;
    assert_eq!(shards, [0]);
    reaches(&one, 97.0).await;
    assert_eq!(remaining(&two), Some(98.0));
    assert!(one.stop().await.is_ok());
    assert!(two.stop().await.is_ok());
    delete_keys(&url, &prefix).await;
}

/// Deletes every key under `prefix` on the Redis server at `url`, so
/// repeated runs do not fill the test database.
async fn delete_keys(url: &str, prefix: &str) {
    let client = redis::Client::open(url).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let mut cursor = 0_u64;
    loop {
        let (next, keys): (u64, Vec<String>) = redis::cmd("SCAN")
            .arg(cursor)
            .arg("MATCH")
            .arg(format!("{prefix}*"))
            .arg("COUNT")
            .arg(1000)
            .query_async(&mut connection)
            .await
            .unwrap();
        if !keys.is_empty() {
            let _: u64 = redis::cmd("UNLINK")
                .arg(keys)
                .query_async(&mut connection)
                .await
                .unwrap();
        }
        if next == 0 {
            break;
        }
        cursor = next;
    }
}

#[tokio::test]
async fn a_range_that_splits_an_identify_bucket_is_refused() {
    // Two buckets: shard 1 shares nothing with shard 0, but a range from 1
    // would split the buckets of a process that runs 0..2.
    let process = start(
        builder()
            .sharding(ShardRange::new(1, 2, 4).unwrap())
            .build()
            .unwrap(),
        4,
        2,
    )
    .await;
    let error = timeout(LIMIT, process.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("identify buckets"), "{error}");
}

#[test]
fn ranges_come_from_the_process_ordinal() {
    assert_eq!(
        ShardRange::from_ordinal(0, 16, 64).unwrap(),
        ShardRange::new(0, 16, 64).unwrap()
    );
    assert_eq!(
        ShardRange::from_ordinal(3, 16, 64).unwrap(),
        ShardRange::new(48, 64, 64).unwrap()
    );
    assert!(ShardRange::from_ordinal(4, 16, 64).is_err());
    assert!(ShardRange::from_ordinal(0, 0, 64).is_err());
    assert!(ShardRange::new(0, 16, 64).unwrap().is_aligned(16));
    assert!(
        ShardRange::new(48, 60, 60).unwrap().is_aligned(16),
        "ends at the total"
    );
    assert!(!ShardRange::new(8, 24, 64).unwrap().is_aligned(16));
}

#[test]
fn a_range_off_the_large_bot_shard_multiple_is_refused() {
    let error = builder()
        .sharding(Sharding::range(ShardRange::new(0, 8, 120).unwrap()).multiple_of(16))
        .build()
        .unwrap_err();
    assert!(
        error.to_string().contains("not a multiple of 16"),
        "{error}"
    );
    assert!(
        error.to_string().contains("128"),
        "suggests a total: {error}"
    );
    assert!(
        builder()
            .sharding(Sharding::new().multiple_of(0))
            .build()
            .is_err()
    );
    assert!(
        builder()
            .sharding(Sharding::range(ShardRange::new(0, 16, 128).unwrap()).multiple_of(16))
            .build()
            .is_ok()
    );
}

#[tokio::test]
async fn a_recommended_count_off_the_shard_multiple_is_refused() {
    // Discord recommends 4 shards, but the bot declared 3 as its number.
    let process = start(
        builder()
            .sharding(Sharding::new().multiple_of(3))
            .build()
            .unwrap(),
        4,
        1,
    )
    .await;
    let error = timeout(LIMIT, process.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(error.to_string().contains("4010"), "{error}");
}
