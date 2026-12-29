//! The daily session start limit against a mock Discord and a fake
//! gateway: every IDENTIFY is counted, a lone shard may use the reserve, a
//! shard with no start left waits for the reset, and a mass identify (at
//! startup, after an outage or for a new generation of shards) stops the
//! client before it can use the reserve up.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
// The test waits in real time for the client it runs.
#![allow(clippy::disallowed_methods)]

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use rda::client::{Client, Sharding};
use rda::metrics::GATEWAY_SESSION_STARTS_REMAINING;
use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, Mono, Sleep, SleepImpl, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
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

/// A `GET /gateway/bot` answer: `shards` recommended, `remaining` session
/// starts left, resetting in an hour.
fn gateway_bot(url: &str, shards: u32, remaining: u32, max_concurrency: u32) -> MockResponse {
    MockResponse::json(
        200,
        format!(
            r#"{{"url": "{url}", "shards": {shards}, "session_start_limit": {{"total": 1000,
            "remaining": {remaining}, "reset_after": 3600000,
            "max_concurrency": {max_concurrency}}}}}"#
        ),
    )
}

/// The real clock, moved forward by hand: lets a test skip the hour until
/// the session start limit resets while sockets run in real time.
#[derive(Clone)]
struct ShiftClock {
    real: RealClock,
    shift: Arc<AtomicU64>,
}

impl ShiftClock {
    fn new() -> Self {
        Self {
            real: RealClock::new(),
            shift: Arc::default(),
        }
    }

    fn skip(&self, by: Duration) {
        let millis = u64::try_from(by.as_millis()).unwrap();
        self.shift.fetch_add(millis, Ordering::SeqCst);
    }

    fn shift(&self) -> Duration {
        Duration::from_millis(self.shift.load(Ordering::SeqCst))
    }
}

/// A sleep on a [`ShiftClock`]: checks the shifted time every 10 ms, so a
/// skip wakes it.
struct ShiftSleep {
    clock: ShiftClock,
    deadline: Mono,
    tick: Sleep,
}

impl SleepImpl for ShiftSleep {
    fn poll_sleep(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        loop {
            let now = this.clock.mono();
            if now >= this.deadline {
                return Poll::Ready(());
            }
            if Pin::new(&mut this.tick).poll(cx).is_pending() {
                return Poll::Pending;
            }
            let step = this
                .deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(10));
            this.tick = this.clock.real.sleep(step);
        }
    }

    fn reset(self: Pin<&mut Self>, deadline: Mono) {
        let this = self.get_mut();
        this.deadline = deadline;
        this.tick = this.clock.real.sleep(Duration::ZERO);
    }

    fn deadline(&self) -> Mono {
        self.deadline
    }
}

impl Clock for ShiftClock {
    fn mono(&self) -> Mono {
        self.real.mono().saturating_add(self.shift())
    }
    fn wall(&self) -> Wall {
        let shift = i64::try_from(self.shift().as_millis()).unwrap();
        Wall::from_unix_millis(self.real.wall().as_unix_millis() + shift)
    }
    fn boot(&self) -> Boot {
        self.real.boot()
    }
    fn sleep_until(&self, deadline: Mono) -> Sleep {
        Sleep::new(ShiftSleep {
            clock: self.clone(),
            deadline,
            tick: self.real.sleep(Duration::ZERO),
        })
    }
    fn epoch(&self) -> ClockEpoch {
        self.real.epoch()
    }
    fn subscribe_jumps(&self) -> ClockJumps {
        ClockJumps::never()
    }
}

/// A client running against `discord`, on `clock`, with `configure`
/// applied to its builder; stopped by the returned sender.
fn run(
    discord: &MockDiscord,
    clock: &ShiftClock,
    configure: impl FnOnce(rda::client::ClientBuilder) -> rda::client::ClientBuilder,
) -> (
    Client,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<rda::Result>,
) {
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    let token = Token::new("abc.def").unwrap();
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());
    let client = configure(Client::builder(token.clone()).clock(Arc::clone(&shared)))
        .build()
        .unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter): (Http, _) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, shared)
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
    (client, stop, running)
}

/// The next connection: says HELLO and returns it with its IDENTIFY.
async fn identified(gateway: &FakeGateway) -> (Connection, serde_json::Value) {
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    let identify = timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    (connection, serde_json::from_str(&identify).unwrap())
}

/// Waits until the session start gauge reads `value`.
async fn remaining_reaches(client: &Client, value: f64) {
    timeout(LIMIT, async {
        while client
            .metrics()
            .value(GATEWAY_SESSION_STARTS_REMAINING, &[])
            != Some(value)
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "expected {value} session starts left, the gauge reads {:?}",
            client
                .metrics()
                .value(GATEWAY_SESSION_STARTS_REMAINING, &[])
        )
    });
}

/// The error the client stopped with.
async fn stopped_with(running: tokio::task::JoinHandle<rda::Result>) -> String {
    timeout(LIMIT, running)
        .await
        .expect("the client stops")
        .unwrap()
        .expect_err("the client stops with an error")
        .to_string()
}

#[tokio::test]
async fn a_lone_shard_uses_the_reserve_then_waits_for_the_reset() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 1, 2, 1),
    );
    let clock = ShiftClock::new();
    let (client, stop, running) = run(&discord, &clock, |builder| builder);

    let (mut connection, _) = identified(&gateway).await;
    remaining_reaches(&client, 1.0).await;
    // A new session for the only shard: not a mass identify, so the last
    // start (below the reserve of 5) is used.
    connection.invalid_session(false).await.unwrap();
    let (mut connection, _) = identified(&gateway).await;
    remaining_reaches(&client, 0.0).await;

    // Nothing left: the shard stays offline instead of identifying.
    connection.invalid_session(false).await.unwrap();
    assert!(
        timeout(Duration::from_secs(7), gateway.accept())
            .await
            .is_err(),
        "no connection while no session start is left"
    );
    // The limit resets: the count is read again and the shard identifies.
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 1, 1000, 1),
    );
    clock.skip(Duration::from_secs(3600));
    let (mut connection, identify) = identified(&gateway).await;
    assert_eq!(identify["d"]["shard"][0], 0);
    remaining_reaches(&client, 999.0).await;
    connection.ready("session-1", "").await.unwrap();
    assert_eq!(
        discord.calls_to(Method::Get, "/gateway/bot").len(),
        2,
        "one refresh after the reset"
    );

    let _ = stop.send(());
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_startup_that_would_use_the_reserve_is_refused() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    // Three shards need three starts plus the reserve of five.
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 3, 7, 16),
    );
    let (_client, _stop, running) = run(&discord, &ShiftClock::new(), |builder| builder);
    let error = stopped_with(running).await;
    assert!(error.contains("down to its reserve"), "{error}");
    assert!(error.contains("resets in 1 h"), "{error}");

    // Allowed explicitly, the same startup goes ahead.
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 3, 7, 16),
    );
    let (client, stop, running) = run(&discord, &ShiftClock::new(), |builder| {
        builder.sharding(Sharding::new().allow_mass_identify())
    });
    for _ in 0..3 {
        let (mut connection, _) = identified(&gateway).await;
        connection.ready("session", "").await.unwrap();
    }
    remaining_reaches(&client, 4.0).await;
    let _ = stop.send(());
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_configured_reserve_replaces_the_default() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    // Three shards and 9 starts: enough with the default reserve of five,
    // not with a reserve of seven.
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 3, 9, 16),
    );
    let (_client, _stop, running) = run(&discord, &ShiftClock::new(), |builder| {
        builder.sharding(Sharding::new().session_start_reserve(7))
    });
    let error = stopped_with(running).await;
    assert!(error.contains("down to its reserve"), "{error}");
}

#[tokio::test]
async fn a_mass_identify_after_an_outage_stops_at_the_reserve() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    // Two shards in one identify bucket, so they identify one after the
    // other: 7 = 2 + the reserve of 5.
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 2, 7, 1),
    );
    let (client, _stop, running) = run(&discord, &ShiftClock::new(), |builder| builder);
    let mut connections = Vec::new();
    for _ in 0..2 {
        let (mut connection, _) = identified(&gateway).await;
        connection.ready("session", "").await.unwrap();
        connections.push(connection);
    }
    remaining_reaches(&client, 5.0).await;

    // Both sessions time out: both shards need a new session at once.
    for connection in &mut connections {
        connection.close(4009, "Session timed out").await.unwrap();
    }
    // The first to identify takes the start that leaves 4; the second
    // would go below the reserve right after it, and stops the client.
    let mut again = Vec::new();
    for _ in 0..2 {
        let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
        connection.hello(45_000).await.unwrap();
        again.push(connection);
    }
    let error = stopped_with(running).await;
    assert!(error.contains("down to its reserve"), "{error}");
    assert_eq!(
        client
            .metrics()
            .value(GATEWAY_SESSION_STARTS_REMAINING, &[]),
        Some(4.0)
    );
}

#[tokio::test]
async fn a_new_generation_of_shards_counts_its_starts() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 1, 1000, 16),
    );
    // Read again for the new generation: Discord counted the first start.
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 2, 999, 16),
    );
    let clock = ShiftClock::new();
    let (client, stop, running) = run(&discord, &clock, |builder| builder);
    let (mut old, _) = identified(&gateway).await;
    old.ready("old", "").await.unwrap();
    remaining_reaches(&client, 999.0).await;

    old.close(4011, "Sharding required").await.unwrap();
    for _ in 0..2 {
        let (mut connection, identify) = identified(&gateway).await;
        assert_eq!(identify["d"]["shard"][1], 2);
        connection.ready("new", "").await.unwrap();
    }
    remaining_reaches(&client, 997.0).await;
    let _ = stop.send(());
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn a_new_generation_that_would_use_the_reserve_is_refused() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 1, 1000, 16),
    );
    // Four new shards need four starts plus the reserve of five.
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        gateway_bot(gateway.url(), 4, 8, 16),
    );
    let (_client, _stop, running) = run(&discord, &ShiftClock::new(), |builder| builder);
    let (mut old, _) = identified(&gateway).await;
    old.ready("old", "").await.unwrap();
    old.close(4011, "Sharding required").await.unwrap();
    let error = stopped_with(running).await;
    assert!(error.contains("down to its reserve"), "{error}");
    assert!(
        timeout(Duration::from_millis(200), gateway.accept())
            .await
            .is_err(),
        "no shard of the new generation connected"
    );
}
