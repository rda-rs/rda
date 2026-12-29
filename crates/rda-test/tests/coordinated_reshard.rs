//! Resharding a bot whose shards run in two processes that share a Redis
//! store: close code 4011 on one process's shard makes both start their
//! part of a new shard generation, held until every new shard is
//! connected, and then cut over together; with persisted sessions, a
//! restart after the cut-over resumes the new generation's sessions. Runs
//! only when `RDA_TEST_REDIS_URL` names a Redis server.

#![cfg(feature = "gateway")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::client::{BotPresence, Client, ClientBuilder};
use rda::config::ShardRange;
use rda::event::MessageDelete;
use rda::metrics::{GATEWAY_RESHARDS_TOTAL, GATEWAY_SHARD_GENERATION};
use rda::persist::Persistence;
use rda::redis::RedisStore;
use rda::store::Store;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_store::generation::{GenerationRecord, GenerationStore};
use rda_store::session::SessionStore;
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(30);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 32768,
    "flags_new": "32768", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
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
        Self::start_with(range, store, false).await
    }

    /// Like [`start`](Self::start), persisting the sessions in the store
    /// when `persist` is set.
    async fn start_with(range: ShardRange, store: Store, persist: bool) -> Self {
        Self::start_built(range, store, |builder| {
            if persist {
                builder.persist_sessions(Persistence::new())
            } else {
                builder
            }
        })
        .await
    }

    /// Like [`start`](Self::start), with a client that `configure` adjusts.
    async fn start_built(
        range: ShardRange,
        store: Store,
        configure: impl FnOnce(ClientBuilder) -> ClientBuilder,
    ) -> Self {
        let gateway = FakeGateway::start().await.unwrap();
        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Get,
            "/applications/@me",
            MockResponse::json(200, APPLICATION),
        );
        let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
        let handled = Arc::clone(&seen);
        let builder = Client::builder(Token::new("test.token").unwrap())
            .store(store)
            .sharding(range)
            .on(move |event: MessageDelete| {
                let handled = Arc::clone(&handled);
                async move {
                    handled.lock().unwrap().push(event.id.get());
                    Ok(())
                }
            });
        let process = Self {
            client: configure(builder).build().unwrap(),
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
        // discord: developers/events/gateway.mdx, "Get Gateway Bot" response shape.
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

    /// Accepts `count` connections, says HELLO and reads each RESUME;
    /// returns the session IDs resumed, sorted.
    async fn resumed(&self, count: usize) -> (Vec<Connection>, Vec<String>) {
        let mut connections = Vec::new();
        let mut sessions = Vec::new();
        for _ in 0..count {
            let mut connection = timeout(LIMIT, self.gateway.accept())
                .await
                .expect("a shard connects")
                .unwrap();
            connection.hello(45_000).await.unwrap();
            let resume = timeout(LIMIT, connection.expect_op(6))
                .await
                .expect("the shard resumes")
                .unwrap();
            let resume: serde_json::Value = serde_json::from_str(&resume).unwrap();
            sessions.push(resume["d"]["session_id"].as_str().unwrap().to_owned());
            connections.push(connection);
        }
        sessions.sort();
        (connections, sessions)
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
    let store = Store::from_redis;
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
    // A presence reaches the shards each process runs now, not those of
    // the old count.
    two.client.set_presence(BotPresence::idle()).await.unwrap();
    for (connection, shard, _) in &mut new_two {
        let update = timeout(LIMIT, connection.expect_op(3))
            .await
            .unwrap_or_else(|_| panic!("shard {shard} sends the presence"))
            .unwrap();
        assert!(update.contains("idle"), "{update}");
    }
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

#[tokio::test]
async fn a_restart_after_the_cut_over_resumes_the_new_generation() {
    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let prefix = format!(
        "rda-test:reshard-persist:{}:{}:",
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
    let store = Store::from_redis;
    let range = ShardRange::new(0, 2, 2).unwrap();
    let first = Process::start_with(range, store(connect().await), true).await;
    let mut old = first.connect(2).await;
    for (connection, number, _) in &mut old {
        connection
            .ready(&format!("old-{number}"), "")
            .await
            .unwrap();
    }
    first.recommend(3);
    old[0].0.close(4011, "Sharding required").await.unwrap();
    // The new shards take their leases in generation 1, then identify.
    let mut new = first.connect(3).await;
    assert_eq!(
        new.iter().map(|(_, n, t)| (*n, *t)).collect::<Vec<_>>(),
        [(0, 3), (1, 3), (2, 3)]
    );
    for (connection, number, _) in &mut new {
        connection
            .ready(&format!("new-{number}"), "")
            .await
            .unwrap();
    }
    eventually("the process cut over", || {
        first.metric(GATEWAY_SHARD_GENERATION, &[]) == Some(1.0)
    })
    .await;
    // The replaced shard ends its session.
    let code = timeout(LIMIT, old[1].0.expect_close())
        .await
        .expect("the old shard closes")
        .unwrap();
    assert_eq!(code, Some(1000));
    new[1]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(7))
        .await
        .unwrap();
    wait_for(&first.seen, 1).await;
    assert!(first.stop().await.is_ok());

    // Saved per generation: the old generation left nothing.
    let redis = connect().await;
    let sessions = SessionStore::new(Arc::new(redis.clone()), Arc::new(redis));
    for shard in 0..3 {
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
    assert!(sessions.load(1).await.unwrap().is_none());

    // The next deploy, with the old configuration, runs generation 1 and
    // resumes its sessions (on its own gateway: the sessions name no
    // resume URL).
    let second = Process::start_with(range, store(connect().await), true).await;
    second.recommend(3);
    let (_connections, resumed) = second.resumed(3).await;
    assert_eq!(resumed, ["new-0", "new-1", "new-2"]);
    assert_eq!(second.metric(GATEWAY_SHARD_GENERATION, &[]), Some(1.0));
    assert!(second.stop().await.is_ok());
    delete_keys(&url, &prefix).await;
}

/// The guild 40 is on shard 0 of 2 and of 3; this one is on shard 1 of 2,
/// so another process serves it, and on shard 0 of 3.
#[cfg(feature = "cache")]
const MOVING: u64 = (3 << 22) + 1;

#[cfg(feature = "cache")]
#[tokio::test]
async fn a_new_generation_leaves_the_cache_of_the_serving_shards_intact() {
    use rda_cache::{CachePolicy, MemberPolicy};
    use rda_model::gateway::Intents;
    use rda_model::id::{GuildId, RoleId};

    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let prefix = format!(
        "rda-test:reshard-cache:{}:{}:",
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
    let process = Process::start_built(
        ShardRange::new(0, 1, 2).unwrap(),
        Store::from_redis(connect().await),
        |builder| {
            builder
                .intents(Intents::GUILDS | Intents::GUILD_MEMBERS | Intents::GUILD_MESSAGES)
                .cache(CachePolicy::default().members(MemberPolicy::all()))
                .chunk_guilds()
        },
    )
    .await;
    let guild_create = |id: u64, member_count: u32| {
        let mut json: serde_json::Value = serde_json::from_str(include_str!(
            "../../rda-model/tests/fixtures/guild_create.json"
        ))
        .unwrap();
        json["id"] = id.to_string().into();
        json["member_count"] = member_count.into();
        json.to_string()
    };
    let role = |id: u64| {
        format!(
            r#"{{"guild_id": "40", "role": {{"id": "{id}", "name": "r", "color": 0, "colors":
            {{"primary_color": 0, "secondary_color": null, "tertiary_color": null}},
            "hoist": false, "position": 1, "permissions": "0", "managed": false,
            "mentionable": false, "flags": 0}}}}"#
        )
    };
    let cache = process.client.cache().unwrap().clone();
    let has_role = |id: u64| {
        cache
            .guild(GuildId::new(40).unwrap())
            .is_some_and(|guild| guild.structure().role(RoleId::new(id).unwrap()).is_some())
    };
    let moving = GuildId::new(MOVING).unwrap();

    let mut old = process.connect(1).await;
    old[0].0.ready("old-0", "").await.unwrap();
    old[0]
        .0
        .dispatch("GUILD_CREATE", &guild_create(40, 1))
        .await
        .unwrap();
    old[0]
        .0
        .dispatch("GUILD_ROLE_CREATE", &role(1))
        .await
        .unwrap();
    eventually("the first role is cached", || has_role(1)).await;

    // A new generation is prepared, and given up once its shard sent the
    // guilds it is to serve.
    let generations = GenerationStore::new(Arc::new(connect().await));
    let lead = Duration::from_secs(120);
    let seen = GenerationRecord::new(0, 2);
    generations.request(&seen, 3, lead).await.unwrap();
    let mut new = process.connect(1).await;
    assert_eq!((new[0].1, new[0].2), (0, 3));
    new[0].0.ready("given-up", "").await.unwrap();
    for (guild, members) in [(40, 3), (MOVING, 3)] {
        new[0]
            .0
            .dispatch("GUILD_CREATE", &guild_create(guild, members))
            .await
            .unwrap();
    }
    new[0]
        .0
        .dispatch("GUILD_ROLE_CREATE", &role(2))
        .await
        .unwrap();
    eventually("the new shard's events are cached", || has_role(2)).await;
    assert!(has_role(1), "the guild was not replaced");
    assert!(cache.guild(moving).is_some());
    old[0]
        .0
        .dispatch("GUILD_ROLE_CREATE", &role(3))
        .await
        .unwrap();
    eventually("the serving shard is still heard", || has_role(3)).await;
    generations.abort(1).await.unwrap();
    let _ = timeout(LIMIT, new[0].0.expect_close()).await.unwrap();
    eventually("the other process's guild is dropped again", || {
        cache.guild(moving).is_none()
    })
    .await;
    old[0]
        .0
        .dispatch("GUILD_ROLE_CREATE", &role(4))
        .await
        .unwrap();
    eventually("the serving shard is heard afterwards", || has_role(4)).await;

    // The next one takes over; the other process's shards are ready.
    generations.request(&seen, 3, lead).await.unwrap();
    let mut new = process.connect(1).await;
    new[0].0.ready("new-0", "").await.unwrap();
    for (guild, members) in [(40, 3), (MOVING, 3)] {
        new[0]
            .0
            .dispatch("GUILD_CREATE", &guild_create(guild, members))
            .await
            .unwrap();
    }
    eventually("the moving guild is cached", || {
        cache.guild(moving).is_some()
    })
    .await;
    generations.mark_ready(1, 1, 3).await.unwrap();
    eventually("the process cuts over", || {
        process.metric(GATEWAY_SHARD_GENERATION, &[]) == Some(1.0)
    })
    .await;
    assert!(has_role(4), "the guild was not replaced");
    // The members of the guild it took over are asked for; the other
    // guild's are all there.
    let request = timeout(LIMIT, new[0].0.expect_op(8))
        .await
        .unwrap()
        .unwrap();
    let request: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(request["d"]["guild_id"], MOVING.to_string());
    new[0]
        .0
        .dispatch("GUILD_ROLE_CREATE", &role(5))
        .await
        .unwrap();
    eventually("the new shard is heard", || has_role(5)).await;

    assert!(process.stop().await.is_ok());
    delete_keys(&url, &prefix).await;
}

#[tokio::test]
async fn a_lease_lost_while_the_new_shards_wait_gives_the_generation_up() {
    let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
        return;
    };
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let prefix = format!(
        "rda-test:reshard-lease:{}:{}:",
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
    let process = Process::start_built(
        ShardRange::new(0, 1, 2).unwrap(),
        Store::from_redis(connect().await),
        |builder| builder.persist_sessions(Persistence::new().lease_ttl(Duration::from_secs(3))),
    )
    .await;
    let mut old = process.connect(1).await;
    old[0].0.ready("old-0", "").await.unwrap();
    let mut redis = redis::Client::open(url.as_str())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let mut leases = async || -> Vec<String> {
        redis::cmd("KEYS")
            .arg(format!("{prefix}*lease:*"))
            .query_async(&mut redis)
            .await
            .unwrap()
    };
    let before = leases().await;

    let generations = GenerationStore::new(Arc::new(connect().await));
    generations
        .request(&GenerationRecord::new(0, 2), 3, Duration::from_secs(120))
        .await
        .unwrap();
    let mut new = process.connect(1).await;
    new[0].0.ready("new-0", "").await.unwrap();
    let ready = async || {
        let record = generations.load(2).await.unwrap();
        record.next.map(|next| next.ready_shards())
    };
    timeout(LIMIT, async {
        while ready().await != Some(1) {
            clock.sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the new shard is reported ready");

    // The new shard's lease is gone: it must not take over.
    for key in leases().await {
        if !before.contains(&key) && !key.ends_with(":fence") {
            let mut connection = redis::Client::open(url.as_str())
                .unwrap()
                .get_multiplexed_async_connection()
                .await
                .unwrap();
            let _: u64 = redis::cmd("DEL")
                .arg(&key)
                .query_async(&mut connection)
                .await
                .unwrap();
        }
    }
    let _ = timeout(LIMIT, new[0].0.expect_close()).await.unwrap();
    timeout(LIMIT, async {
        while ready().await.is_some() {
            clock.sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the generation is given up");
    assert!(process.metric(GATEWAY_RESHARDS_TOTAL, &["aborted"]) >= Some(1.0));
    assert_eq!(process.metric(GATEWAY_RESHARDS_TOTAL, &["cut_over"]), None);
    // The old shard serves on.
    old[0]
        .0
        .dispatch("MESSAGE_DELETE", &deleted(1))
        .await
        .unwrap();
    wait_for(&process.seen, 1).await;

    assert!(process.stop().await.is_ok());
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
