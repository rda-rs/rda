//! The gateway proxy against a fake gateway and a real Redis server. The
//! tests run only when `RDA_TEST_REDIS_URL` (for example
//! `redis://127.0.0.1:6379/15`) or `RDA_TEST_REDIS_CLUSTER_URLS` is set and
//! pass trivially otherwise.

// Unique key prefixes across runs come from the system time.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::time::Duration;

use rda_gateway::source::{Deliveries, Delivery, EventSource};
use rda_redis::RedisStore;
use rda_redis::broker::RedisBroker;
use rda_rt::tokio::{Cancellation, RealClock};
use rda_test::gateway::{Connection, FakeGateway};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use rda_base::time::Clock as _;
use rda_gateway::persist::{ParkedSession, SessionPark, StoredSession};
use rda_gateway::pipeline::watermark::Watermark;
use rda_gateway::shard::session::ShardId;
use rda_store::conformance::{FlakyLeases, LeaseAnswer, LeaseCall};
use rda_store::session::{SessionStore, SnapshotStore};
use rda_store::{Lease, Memory};

use super::config::{GatewayConfig, Shards};
use super::fatal::{Manage, manage};
use super::leases::ShardLeases;
use super::leases::tests::pass;
use crate::test_redis;
pub(crate) use crate::test_redis::{cleanup, url as redis_url};

use super::{GatewayStats, Leasing, SESSION_LEASE, Stopped, resumable, run, save};

const LIMIT: Duration = Duration::from_secs(60);

pub(crate) fn prefix(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda-test:{test}:{nanos}:")
}

/// The settings of a proxy running shard 0 of 1 against `gateway`.
pub(crate) fn config(url: &str, prefix: &str, gateway: &FakeGateway) -> GatewayConfig {
    config_for(url, prefix, gateway.url())
}

/// The settings of a proxy running shard 0 of 1 against the gateway at
/// `gateway_url`.
fn config_for(url: &str, prefix: &str, gateway_url: &str) -> GatewayConfig {
    GatewayConfig {
        token: rda_model::secret::Token::new("test.token").unwrap(),
        intents: rda_model::gateway::Intents::GUILDS | rda_model::gateway::Intents::GUILD_MESSAGES,
        shards: Some(Shards {
            start: 0,
            end: 1,
            total: 1,
        }),
        redis_url: url.to_owned(),
        redis_tls: crate::tls::TlsFiles::default(),
        broker: super::config::BrokerChoice::Redis,
        prefix: prefix.to_owned(),
        partitions: 4,
        max_len: 10_000,
        keys: None,
        upstream: "http://127.0.0.1:1".to_owned(),
        gateway_url: Some(gateway_url.to_owned()),
        max_concurrency: 1,
        shutdown_grace: Duration::from_secs(10),
        metrics_listen: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        snapshot_secret: None,
        tls: None,
        projection: None,
        allow_mass_identify: false,
        session_start_reserve: None,
        auto_defer_after: None,
        otlp: None,
    }
}

/// A running proxy and its stop switch.
pub(crate) struct Proxy {
    pub(crate) stats: Arc<GatewayStats>,
    pub(crate) cache: Arc<rda_cache::Cache>,
    pub(crate) stop: oneshot::Sender<()>,
    pub(crate) running: tokio::task::JoinHandle<Stopped>,
}

pub(crate) fn start(config: GatewayConfig) -> Proxy {
    let (stop, stopped) = oneshot::channel::<()>();
    let stats = Arc::new(GatewayStats::default());
    let cache = Arc::new(rda_cache::Cache::with_policy(super::minimal_policy()));
    let running = tokio::spawn(run(
        config,
        Arc::clone(&cache),
        Arc::new(RealClock::new()),
        Arc::clone(&stats),
        async {
            let _ = stopped.await;
        },
    ));
    Proxy {
        stats,
        cache,
        stop,
        running,
    }
}

/// Stops `proxy` and checks that it closed `connection` resumably.
pub(crate) async fn stop(proxy: Proxy, connection: &mut Connection) {
    proxy.stop.send(()).unwrap();
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000),
        "the session stays resumable"
    );
    let stopped = timeout(LIMIT, proxy.running).await.unwrap().unwrap();
    assert!(matches!(stopped, Stopped::Clean), "{stopped:?}");
}

pub(crate) fn message(id: u64, guild: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "20", "guild_id": "{guild}", "type": 0, "content": "m{id}",
            "author": {{"id": "40", "username": "a", "discriminator": "0", "avatar": null, "global_name": null}},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
            "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
            "edited_timestamp": null, "flags": 0, "components": []}}"#
    )
}

/// A consumer of the broker, handing over each delivery's event name and
/// sequence number (and acknowledging it).
pub(crate) fn consume(
    broker: RedisBroker,
) -> (mpsc::UnboundedReceiver<(String, u64, String)>, Cancellation) {
    let consumer = broker
        .consumer("test")
        .lease_ttl(Duration::from_secs(1))
        .poll(Duration::from_millis(50));
    let (deliveries, mut received) = Deliveries::channel(64);
    let cancel = Cancellation::new();
    let (seen, events) = mpsc::unbounded_channel();
    tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    tokio::spawn(async move {
        while let Some(delivery) = received.recv().await {
            let Delivery { envelope, .. } = &delivery;
            if &*envelope.t == rda_gateway::source::control::SHARD_GUILDS {
                continue;
            }
            let _ = seen.send((
                envelope.t.to_string(),
                envelope.seq,
                envelope.session_id.to_string(),
            ));
        }
    });
    (events, cancel)
}

#[tokio::test]
async fn a_redis_url_with_tls_is_connected_to_with_tls() {
    use tokio::io::AsyncReadExt as _;

    rda_rt::tls::TlsBackend::install_default().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("rediss://{}", listener.local_addr().unwrap());
    let server = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        stream.read_u8().await.unwrap()
    };
    let first = tokio::select! {
        store = RedisStore::builder(&url).connect() => panic!("{:?}", store.err()),
        first = server => first,
    };
    // RFC 8446, section 5.1: a record of type 22 is a handshake.
    assert_eq!(first, 22);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_are_published_and_a_restart_resumes_without_loss() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-gateway");
    let gateway = FakeGateway::start().await.unwrap();
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let (mut events, consuming) = consume(RedisBroker::new(store).partitions(4));

    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    for id in [2, 3] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 30 + id))
            .await
            .unwrap();
    }
    let mut got = Vec::new();
    for _ in 0..3 {
        got.push(timeout(LIMIT, events.recv()).await.unwrap().unwrap());
    }
    got.sort_by_key(|(_, seq, _)| *seq);
    assert_eq!(
        got.iter()
            .map(|(t, seq, _)| (t.as_str(), *seq))
            .collect::<Vec<_>>(),
        [("READY", 1), ("MESSAGE_CREATE", 2), ("MESSAGE_CREATE", 3)]
    );
    assert!(got.iter().all(|(.., session)| session == "session-1"));
    stop(proxy, &mut connection).await;

    // The next proxy process resumes from the published watermark.
    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(
        resume.contains(r#""session_id":"session-1""#) && resume.contains(r#""seq":3"#),
        "{resume}"
    );
    // Discord replays what happened while the proxy was down.
    connection.set_seq(3);
    for id in [4, 5] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 30 + id))
            .await
            .unwrap();
    }
    connection.dispatch("RESUMED", "null").await.unwrap();
    let mut got = Vec::new();
    for _ in 0..3 {
        got.push(timeout(LIMIT, events.recv()).await.unwrap().unwrap());
    }
    got.sort_by_key(|(_, seq, _)| *seq);
    assert_eq!(
        got.iter()
            .map(|(t, seq, s)| (t.as_str(), *seq, s.as_str()))
            .collect::<Vec<_>>(),
        [
            ("MESSAGE_CREATE", 4, "session-1"),
            ("MESSAGE_CREATE", 5, "session-1"),
            ("RESUMED", 6, "session-1")
        ]
    );
    // Events of so many guilds that every partition gets some: a repeat would
    // come before them.
    let last = 100..140;
    for id in last.clone() {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, id << 22))
            .await
            .unwrap();
    }
    let mut got = Vec::new();
    for _ in last {
        let (_, seq, _) = timeout(LIMIT, events.recv()).await.unwrap().unwrap();
        got.push(seq);
    }
    got.sort_unstable();
    assert_eq!(got, (7..47).collect::<Vec<u64>>(), "nothing twice");
    stop(proxy, &mut connection).await;
    consuming.cancel();
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shard_whose_lease_was_lost_comes_back_with_its_session() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("lease-lost");
    let gateway = FakeGateway::start().await.unwrap();
    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("first", "").await.unwrap();
    connection
        .dispatch("MESSAGE_CREATE", &message(1, 5))
        .await
        .unwrap();

    let lease = format!("{prefix}{{lease:{}}}", SessionStore::lease_key(0));
    let fence = format!("{lease}:fence");

    // Redis lost the lease: the shard closes resumably, and resumes its
    // session once the lease is back.
    assert_eq!(
        test_redis::run::<u64>(&url, redis::cmd("DEL").arg(&lease)).await,
        1
    );
    let code = timeout(LIMIT, connection.expect_close()).await.unwrap();
    assert_eq!(code.unwrap(), Some(4000), "the session stays resumable");
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    let resume: serde_json::Value = serde_json::from_str(&resume).unwrap();
    assert_eq!(resume["d"]["session_id"], "first");
    assert_eq!(resume["d"]["seq"], 2, "everything received was published");
    connection.set_seq(2);
    connection.dispatch("RESUMED", "{}").await.unwrap();

    // Another process had the lease meanwhile: the shard's session is not
    // known to be its own any more.
    let _: u64 = test_redis::run::<u64>(&url, redis::cmd("INCR").arg(&fence)).await;
    assert_eq!(
        test_redis::run::<u64>(&url, redis::cmd("DEL").arg(&lease)).await,
        1
    );
    let _ = timeout(LIMIT, connection.expect_close()).await.unwrap();
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("second", "").await.unwrap();
    assert!(!proxy.running.is_finished(), "the proxy never stopped");
    stop(proxy, &mut connection).await;
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn published_events_are_projected_into_redis_for_other_processes() {
    use rda_redis::{RedisCacheProjection, RedisStore};

    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-projection");
    let gateway = FakeGateway::start().await.unwrap();
    let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
    let fixture = include_str!("../../../rda-model/tests/fixtures/guild_create.json");
    let mut settings = config(&url, &prefix, &gateway);
    settings.projection = Some(super::config::Projection {
        members: 10,
        voice_states: true,
        ttl: Duration::from_secs(3600),
    });
    let proxy = start(settings);
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection.dispatch("GUILD_CREATE", fixture).await.unwrap();
    let channel = r#"{"id":"77","guild_id":"197038439483310086","name":"news","type":0,"position":3,"permission_overwrites":[],"flags":0}"#;
    connection
        .dispatch("CHANNEL_CREATE", channel)
        .await
        .unwrap();

    // Another process reads what the proxy projected.
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let reader = RedisCacheProjection::new(store);
    let news = rda_model::id::ChannelId::new(77).unwrap();
    timeout(LIMIT, async {
        while reader.channel(news).await.unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(reader.guild(guild).await.unwrap().is_some());
    let member = rda_model::id::UserId::new(80_351_110_224_678_912).unwrap();
    assert!(
        reader.member(guild, member).await.unwrap().is_some(),
        "the projection keeps members the proxy's cache does not"
    );
    let thread = rda_model::id::ChannelId::new(41_771_983_423_143_939).unwrap();
    assert!(reader.thread(thread).await.unwrap().is_some());
    assert!(
        reader.voice_state(guild, member).await.unwrap().is_some(),
        "voice states were turned on"
    );
    let position = reader.position(guild).await.unwrap().unwrap();
    assert_eq!(
        Some(position),
        proxy.cache.guild(guild).unwrap().applied(),
        "the same stream position as the proxy's cache"
    );
    stop(proxy, &mut connection).await;
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cache_follows_the_published_events_across_a_restart() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-cache");
    let gateway = FakeGateway::start().await.unwrap();
    let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
    let fixture = include_str!("../../../rda-model/tests/fixtures/guild_create.json");

    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection.dispatch("GUILD_CREATE", fixture).await.unwrap();
    timeout(LIMIT, async {
        while proxy.cache.guild(guild).is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let applied = proxy.cache.guild(guild).unwrap().applied();
    assert!(applied.is_some(), "positioned at its stream entry");
    let member = rda_model::id::UserId::new(80_351_110_224_678_912).unwrap();
    assert!(
        proxy.cache.guild(guild).unwrap().member(member).is_none(),
        "only the bot's own member is kept"
    );
    stop(proxy, &mut connection).await;

    // The next process resumes, so no GUILD_CREATE comes: the cache comes
    // back from the snapshot saved with the session.
    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    let restored = proxy.cache.guild(guild).expect("restored before resuming");
    assert_eq!(restored.applied(), applied);
    assert_eq!(restored.structure().channels().count(), 2);
    connection.set_seq(2);
    connection.dispatch("RESUMED", "null").await.unwrap();
    stop(proxy, &mut connection).await;
    cleanup(&url, &prefix).await;
}

/// The stores and settings for saving and resuming shard 0 of 1 in
/// memory, with leases whose answers the test controls.
struct Saving {
    clock: rda_rt::test::TestClock,
    store: Arc<FlakyLeases>,
    sessions: SessionStore,
    snapshots: SnapshotStore,
    cache: Arc<rda_cache::Cache>,
    config: GatewayConfig,
}

const SHARD: ShardId = ShardId::SINGLE;

fn saving() -> Saving {
    let clock =
        rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(1_700_000_000_000));
    let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
    let store = Arc::new(FlakyLeases::new(memory.clone(), Arc::new(clock.clone())));
    Saving {
        sessions: SessionStore::new(memory.clone(), store.clone()),
        snapshots: SnapshotStore::new(memory),
        store,
        cache: Arc::new(rda_cache::Cache::with_policy(super::minimal_policy())),
        config: config_for("redis://unused", "unused:", "ws://127.0.0.1:1"),
        clock,
    }
}

impl Saving {
    /// The lease of shard 0, renewed by the returned leases.
    async fn lease(&self) -> (ShardLeases, Lease) {
        let leases = ShardLeases::start(
            self.sessions.clone(),
            SESSION_LEASE,
            Arc::new(self.clock.clone()),
            Box::new(|_, _| {}),
        );
        let lease = self
            .sessions
            .acquire(SHARD.number(), "proxy", SESSION_LEASE)
            .await
            .unwrap()
            .unwrap();
        leases.push(lease.clone(), self.clock.mono());
        (leases, lease)
    }

    /// Shard 0 with a parked session whose events up to `seq` are done.
    fn parked(&self, seq: u64) -> [(ShardId, Option<StoredSession>, SessionPark); 1] {
        let mut watermark = Watermark::new(64);
        watermark.new_session();
        for seq in 1..=seq {
            drop(watermark.issue(seq, self.clock.mono()));
        }
        let park = SessionPark::new();
        park.park(ParkedSession::new(
            "session-a".to_owned(),
            Some("wss://gateway-us-east1-b.discord.gg".to_owned()),
            seq,
            watermark,
            self.clock.wall(),
        ));
        [(SHARD, None, park)]
    }

    /// The ID the next snapshot of shard 0 gets: the store time.
    fn next_snapshot(&self) -> u64 {
        u64::try_from(self.clock.wall().as_unix_millis()).unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn a_saved_session_and_its_snapshot_are_resumed_once() {
    let saving = saving();
    let (leases, _) = saving.lease().await;
    let held = saving.parked(7);
    let snapshot = saving.next_snapshot();
    save(
        &saving.sessions,
        &saving.snapshots,
        &saving.cache,
        &leases,
        &held,
        &saving.config,
        &saving.clock,
    )
    .await;
    leases.release().await;
    let record = saving.sessions.load(0).await.unwrap().expect("saved");
    assert_eq!(record.watermark_seq, 7);
    assert_eq!(record.snapshot, Some(snapshot));

    let (leases, lease) = saving.lease().await;
    let stored = resumable(
        &saving.sessions,
        &saving.snapshots,
        &saving.cache,
        SHARD,
        &lease,
        &saving.config,
        &saving.clock,
    )
    .await
    .expect("resumed");
    assert_eq!(stored.seq, 7);
    assert_eq!(
        saving.sessions.load(0).await.unwrap(),
        None,
        "a crash later in the run must not resume the old watermark"
    );
    assert_eq!(saving.snapshots.get(0, snapshot).await.unwrap(), None);
    leases.release().await;
}

#[tokio::test(start_paused = true)]
async fn a_snapshot_whose_session_could_not_be_saved_is_deleted() {
    let saving = saving();
    let (leases, _) = saving.lease().await;
    let held = saving.parked(3);
    let snapshot = saving.next_snapshot();
    // The snapshot is written, then the fenced save of the record fails.
    saving
        .store
        .answer(LeaseCall::Current, LeaseAnswer::Unavailable);
    save(
        &saving.sessions,
        &saving.snapshots,
        &saving.cache,
        &leases,
        &held,
        &saving.config,
        &saving.clock,
    )
    .await;
    saving.store.answer(LeaseCall::Current, LeaseAnswer::Normal);
    leases.release().await;
    assert_eq!(saving.sessions.load(0).await.unwrap(), None);
    assert_eq!(saving.snapshots.get(0, snapshot).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn a_shard_whose_lease_was_given_up_is_not_saved() {
    let saving = saving();
    let (leases, _) = saving.lease().await;
    let held = saving.parked(3);
    let snapshot = saving.next_snapshot();
    saving.store.answer(LeaseCall::Renew, LeaseAnswer::Conflict);
    save(
        &saving.sessions,
        &saving.snapshots,
        &saving.cache,
        &leases,
        &held,
        &saving.config,
        &saving.clock,
    )
    .await;
    leases.release().await;
    assert_eq!(saving.sessions.load(0).await.unwrap(), None);
    assert_eq!(
        saving.snapshots.get(0, snapshot).await.unwrap(),
        None,
        "nothing is written without the lease"
    );
}

#[tokio::test(start_paused = true)]
async fn a_lease_of_a_new_generation_lost_while_waiting_is_taken_again() {
    let Saving {
        clock,
        store,
        sessions,
        snapshots,
        cache,
        config,
    } = saving();
    let next = sessions.clone().generation(1);
    let other = next
        .acquire(1, "other", SESSION_LEASE * 10)
        .await
        .unwrap()
        .unwrap();
    let (losses, _lost) = mpsc::unbounded_channel();
    let leasing = Leasing {
        losses,
        sessions,
        snapshots,
        cache,
        config: Arc::new(config),
        owner: "proxy".to_owned(),
        clock: Arc::new(clock.clone()),
    };
    let shards = Shards {
        start: 0,
        end: 2,
        total: 2,
    };
    let taking = tokio::spawn(leasing.take(1, shards, false, Cancellation::new()));
    // The lease of shard 0 is lost while another process holds shard 1.
    pass(&clock, Duration::from_secs(1)).await;
    store.answer(LeaseCall::Renew, LeaseAnswer::Conflict);
    pass(&clock, SESSION_LEASE).await;
    store.answer(LeaseCall::Renew, LeaseAnswer::Normal);
    assert!(!taking.is_finished());
    next.release(&other).await.unwrap();
    pass(&clock, SESSION_LEASE * 2).await;
    let taken = timeout(LIMIT, taking).await.unwrap().unwrap().unwrap();
    assert!(taken.leases.get(0).is_some(), "taken again");
    assert!(taken.leases.get(1).is_some());
    taken.leases.release().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interaction_no_worker_reads_is_claimed_and_deferred() {
    use rda_redis::broker::claims::{ClaimHolder, ClaimOutcome, DeferMode, DeferRegistry};
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-auto-defer");
    let gateway = FakeGateway::start().await.unwrap();
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let claims = RedisBroker::new(store).partitions(4).interaction_claims();
    let mut registry = DeferRegistry::new();
    registry.command(None, "stats", DeferMode::auto(true));
    claims
        .publish_registry(&registry, Duration::from_secs(60))
        .await
        .unwrap();
    let mut config = config(&url, &prefix, &gateway);
    config.auto_defer_after = Some(Duration::from_millis(200));
    let proxy = start(config);
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection
        .dispatch(
            "INTERACTION_CREATE",
            r#"{"id":"31","application_id":"5","type":2,"token":"tok","guild_id":"30",
                "data":{"id":"6","type":1,"name":"stats"}}"#,
        )
        .await
        .unwrap();
    // No worker reads it: the proxy claims it and sends the defer (to an
    // upstream that is not there, so it fails and the claim is released).
    timeout(LIMIT, async {
        while proxy.stats.defer.get(super::defer::Outcome::Failed) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the proxy deferred the interaction");
    assert_eq!(
        claims
            .claim(
                rda_model::id::InteractionId::new(31).unwrap(),
                ClaimHolder::Worker
            )
            .await
            .unwrap(),
        ClaimOutcome::Taken
    );
    stop(proxy, &mut connection).await;
    cleanup(&url, &prefix).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rejected_token_makes_the_next_start_wait_until_the_settings_change() {
    let Some(url) = redis_url() else { return };
    let prefix = prefix("proxy-fatal");
    let gateway = FakeGateway::start().await.unwrap();
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();

    // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
    // "Gateway Close Event Codes": 4004 authentication failed, not
    // reconnectable.
    let proxy = start(config(&url, &prefix, &gateway));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection
        .close(4004, "Authentication failed.")
        .await
        .unwrap();
    let stopped = timeout(LIMIT, proxy.running).await.unwrap().unwrap();
    let Stopped::Config(reason) = stopped else {
        panic!("expected a setting error, got {stopped:?}");
    };
    let markers = super::fatal::markers(&config(&url, &prefix, &gateway), &store);
    let status = markers
        .status()
        .await
        .unwrap()
        .expect("the marker was written");
    assert_eq!(status.count, 1);
    assert_eq!(status.reason, reason);
    assert!(status.reason.contains("token"), "{reason}");
    assert!(status.same_settings);

    // The same settings wait without contacting Discord, live but not
    // ready, and stop cleanly while waiting.
    let proxy = start(config(&url, &prefix, &gateway));
    timeout(LIMIT, async {
        while proxy.stats.fatal().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the proxy reports the fatal error");
    assert!(proxy.stats.fatal().unwrap().contains("token"));
    assert!(
        timeout(Duration::from_secs(1), gateway.accept())
            .await
            .is_err(),
        "no connection while waiting"
    );
    proxy.stop.send(()).unwrap();
    let stopped = timeout(LIMIT, proxy.running).await.unwrap().unwrap();
    assert!(matches!(stopped, Stopped::Clean), "{stopped:?}");
    let shown = manage(&config(&url, &prefix, &gateway), Manage::Status)
        .await
        .unwrap();
    assert!(
        shown.contains("(1 in a row)") && shown.contains("rda-proxy fatal clear"),
        "{shown}"
    );

    // Other intents start at once.
    let mut other = config(&url, &prefix, &gateway);
    other.intents = rda_model::gateway::Intents::GUILDS;
    let proxy = start(other);
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    assert!(proxy.stats.fatal().is_none());
    connection.ready("session-1", gateway.url()).await.unwrap();
    // A run with every shard ready deletes the marker.
    timeout(LIMIT, async {
        while markers.status().await.unwrap().is_some() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the marker is cleared once the proxy is ready");
    stop(proxy, &mut connection).await;

    // By hand.
    markers.record("the bot token is invalid").await;
    let settings = config(&url, &prefix, &gateway);
    assert!(
        manage(&settings, Manage::Clear)
            .await
            .unwrap()
            .starts_with("deleted")
    );
    assert!(markers.status().await.unwrap().is_none());
    assert!(
        manage(&settings, Manage::Status)
            .await
            .unwrap()
            .starts_with("no fatal error marker")
    );
    cleanup(&url, &prefix).await;
}
