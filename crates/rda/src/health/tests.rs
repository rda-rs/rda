use super::*;
use rda_base::time::Wall;
use rda_rt::test::TestClock;

fn monitor() -> (HealthMonitor, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    (HealthMonitor::new(Arc::new(clock.clone())), clock)
}

fn guild(id: u64) -> GuildId {
    GuildId::new(id).unwrap()
}

#[test]
fn a_client_that_never_ran_is_stopped() {
    let (monitor, _) = monitor();
    let health = monitor.snapshot();
    assert_eq!(health.state(), &HealthState::Stopped);
    assert_eq!(health.liveness(), ProbeStatus::Unhealthy);
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);
}

#[tokio::test(start_paused = true)]
async fn starting_becomes_ready_once_every_shard_has_its_guilds() {
    let (monitor, _) = monitor();
    monitor.begin();
    let health = monitor.snapshot();
    assert_eq!(health.state(), &HealthState::Starting);
    assert_eq!(
        health.liveness(),
        ProbeStatus::Degraded,
        "alive while starting"
    );
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);

    monitor.set_shards(0..2, true);
    monitor.ready(0, [guild(10), guild(11)]);
    monitor.ready(1, []);
    let health = monitor.snapshot();
    assert_eq!(health.state(), &HealthState::Starting);
    assert_eq!(
        health.shards(),
        &[
            ShardReadiness::Loading { pending_guilds: 2 },
            ShardReadiness::Ready
        ]
    );

    monitor.guild_arrived(0, guild(10));
    monitor.guild_arrived(0, guild(99));
    assert_eq!(
        monitor.snapshot().shards()[0],
        ShardReadiness::Loading { pending_guilds: 1 },
        "a guild READY did not list changes nothing"
    );
    monitor.guild_arrived(0, guild(11));
    let health = monitor.snapshot();
    assert_eq!(health.state(), &HealthState::Ready);
    assert_eq!(health.liveness(), ProbeStatus::Ok);
    assert_eq!(health.readiness(), ProbeStatus::Ok);
}

#[tokio::test(start_paused = true)]
async fn a_guild_that_never_arrives_holds_the_shard_back_for_the_guild_wait() {
    let (monitor, clock) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(0, [guild(10), guild(11)]);
    clock.advance(GUILD_WAIT - Duration::from_secs(1)).await;
    monitor.guild_arrived(0, guild(10));
    clock.advance(GUILD_WAIT - Duration::from_secs(1)).await;
    assert_eq!(
        monitor.snapshot().state(),
        &HealthState::Starting,
        "the wait restarts with each guild"
    );
    clock.advance(Duration::from_secs(1)).await;
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);
}

#[tokio::test(start_paused = true)]
async fn without_the_guilds_intent_ready_is_enough() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, false);
    monitor.ready(0, [guild(10)]);
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);
}

#[tokio::test(start_paused = true)]
async fn a_reconnect_degrades_and_readiness_fails_after_the_grace_period() {
    let (monitor, clock) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(0, []);
    monitor.disconnected(0, true);
    let health = monitor.snapshot();
    assert_eq!(
        health.state(),
        &HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY)
    );
    assert_eq!(health.shards(), &[ShardReadiness::Resuming]);
    assert_eq!(
        health.readiness(),
        ProbeStatus::Degraded,
        "within the grace"
    );
    assert_eq!(health.liveness(), ProbeStatus::Degraded);

    clock.advance(READINESS_GRACE).await;
    let health = monitor.snapshot();
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);
    assert!(
        health.liveness().passes(),
        "an outage is not a liveness failure"
    );

    monitor.resumed(0);
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);
    assert_eq!(monitor.snapshot().readiness(), ProbeStatus::Ok);
}

#[tokio::test(start_paused = true)]
async fn a_used_up_reconnect_budget_shows_until_the_pause_ends() {
    let (monitor, clock) = monitor();
    monitor.begin();
    monitor.set_shards(0..2, false);
    monitor.ready(0, []);
    monitor.ready(1, []);
    monitor.disconnected(0, true);
    monitor.budget_exhausted(0, Duration::from_secs(30 * 60));
    let health = monitor.snapshot();
    assert_eq!(
        health.state(),
        &HealthState::Degraded(
            DegradedReasons::SHARDS_NOT_READY | DegradedReasons::RECONNECT_BUDGET_EXHAUSTED
        )
    );
    assert_eq!(
        health.shards(),
        &[ShardReadiness::BackingOff, ShardReadiness::Ready]
    );
    assert_eq!(health.shards()[0].to_string(), "backing_off");
    assert!(health.liveness().passes(), "the shard did not stop");
    assert_eq!(
        health.state().to_string(),
        "degraded (shards_not_ready, reconnect_budget_exhausted)"
    );

    clock.advance(Duration::from_secs(30 * 60 - 1)).await;
    assert_eq!(monitor.snapshot().shards()[0], ShardReadiness::BackingOff);
    clock.advance(Duration::from_secs(1)).await;
    let health = monitor.snapshot();
    assert_eq!(
        health.shards()[0],
        ShardReadiness::Resuming,
        "connecting again after the pause"
    );
    assert_eq!(
        health.state(),
        &HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY)
    );
    monitor.ready(0, []);
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);
}

#[tokio::test(start_paused = true)]
async fn a_new_session_after_a_reconnect_loads_its_guilds_again() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(0, []);
    monitor.disconnected(0, true);
    monitor.ready(0, [guild(10)]);
    let health = monitor.snapshot();
    assert_eq!(
        health.state(),
        &HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY),
        "once ready, the client does not go back to starting"
    );
    assert_eq!(
        health.shards(),
        &[ShardReadiness::Loading { pending_guilds: 1 }]
    );
    monitor.guild_arrived(0, guild(10));
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);
}

#[tokio::test(start_paused = true)]
async fn shutdown_drains_then_stops() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(0, []);
    monitor.draining();
    let health = monitor.snapshot();
    assert_eq!(health.state(), &HealthState::Draining);
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);
    assert_eq!(health.liveness(), ProbeStatus::Degraded);
    monitor.finish::<(), String>(&Err("handlers still running".into()));
    assert_eq!(monitor.snapshot().state(), &HealthState::Stopped);
}

#[tokio::test(start_paused = true)]
async fn fatal_is_terminal() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.disconnected(0, false);
    monitor.fatal("the token was rejected".into());
    monitor.draining();
    monitor.finish::<(), String>(&Ok(()));
    let health = monitor.snapshot();
    assert_eq!(
        health.state(),
        &HealthState::Fatal("the token was rejected".into())
    );
    assert_eq!(health.shards(), &[ShardReadiness::Disconnected]);
    assert_eq!(health.liveness(), ProbeStatus::Unhealthy);
    assert_eq!(health.state().to_string(), "fatal: the token was rejected");
}

#[test]
fn an_error_before_shutdown_is_fatal() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.finish::<(), String>(&Err("syncing the commands failed".into()));
    assert_eq!(
        monitor.snapshot().state(),
        &HealthState::Fatal("syncing the commands failed".into())
    );
}

#[test]
fn unknown_shards_are_ignored() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(7, []);
    monitor.disconnected(u32::MAX, false);
    assert_eq!(monitor.snapshot().shards(), &[ShardReadiness::Connecting]);
}

#[test]
fn states_and_reasons_have_names() {
    assert_eq!(
        HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY).to_string(),
        "degraded (shards_not_ready)"
    );
    assert_eq!(DegradedReasons::empty().to_string(), "none");
    assert_eq!(
        DegradedReasons::all().names().last(),
        Some("reconnect_budget_exhausted")
    );
    assert_eq!(DegradedReasons::all().names().count(), 9);
    assert_eq!(ShardReadiness::BackingOff.name(), "backing_off");
    assert_eq!(
        ShardReadiness::Loading { pending_guilds: 3 }.to_string(),
        "loading (3 guilds pending)"
    );
    assert_eq!(
        ShardReadiness::Loading { pending_guilds: 3 }.name(),
        "loading"
    );
}

#[test]
fn presence_traffic_warns_once_above_the_threshold() {
    let traffic = PresenceTraffic::default();
    let window = PresenceTraffic::WINDOW;
    // 70% exactly is not above the threshold.
    let mut warnings = Vec::new();
    for event in 0..window {
        warnings.extend(traffic.count(event % 10 < 7));
    }
    assert!(warnings.is_empty());
    // A window with 80% presences warns, once.
    for event in 0..window {
        warnings.extend(traffic.count(event % 10 < 8));
    }
    assert_eq!(warnings, [80]);
    for _ in 0..window {
        warnings.extend(traffic.count(true));
    }
    assert_eq!(warnings, [80]);
}

#[test]
fn presence_traffic_checks_whole_windows_only() {
    let traffic = PresenceTraffic::default();
    // A burst of presences shorter than a window says nothing yet.
    for _ in 0..PresenceTraffic::WINDOW - 1 {
        assert_eq!(traffic.count(true), None);
    }
    assert_eq!(traffic.count(true), Some(100));
}

#[tokio::test(start_paused = true)]
async fn open_rest_circuit_breakers_report_gateway_only() {
    use rda_http::client::Http;
    use rda_http::route::{Major, Method, Route, RouteKind};
    use rda_rt::tokio::{TaskTracker, TokioRuntime};
    use rda_test::mock::{MockDiscord, MockResponse};

    let (monitor, clock) = monitor();
    let discord = MockDiscord::new();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(rda_model::secret::Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    monitor.set_rest(http.downgrade());
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(0, []);
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);

    // Discord fails every request: the host's breaker opens.
    discord.respond_always(
        Method::Get,
        "/users/@me",
        MockResponse::error(502, 0, "502: Bad Gateway"),
    );
    let me = || {
        Route::new(
            Method::Get,
            "/users/@me",
            Major::None,
            RouteKind::Standard,
            "/users/@me".to_owned(),
        )
    };
    for _ in 0..10 {
        let _ = http.request(&me(), None, Duration::from_secs(10)).await;
    }
    assert!(http.rest_unavailable());
    let health = monitor.snapshot();
    assert_eq!(
        health.state(),
        &HealthState::Degraded(DegradedReasons::GATEWAY_ONLY)
    );
    assert!(health.ready, "events are still served");

    // A successful probe closes it again.
    clock.advance(Duration::from_secs(15)).await;
    discord.respond(Method::Get, "/users/@me", MockResponse::json(200, "{}"));
    http.request(&me(), None, Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(monitor.snapshot().state(), &HealthState::Ready);
}

/// A dispatcher that records the lifecycle notices and refuses the first
/// `full` envelopes.
#[derive(Default)]
struct Handlers {
    notices: Mutex<Vec<Lifecycle>>,
    full: std::sync::atomic::AtomicUsize,
}

impl Dispatch for Handlers {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        let left = self.full.load(Ordering::Relaxed);
        if left > 0 {
            self.full.store(left - 1, Ordering::Relaxed);
            return Err(Overflow(envelope));
        }
        if let Payload::Lifecycle(notice) = envelope.payload {
            self.notices.lock().unwrap().push(notice);
        }
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        0
    }
}

fn lost(will_reconnect: bool) -> Lifecycle {
    Lifecycle::disconnected(None, will_reconnect)
}

#[test]
fn a_lost_connection_is_handed_on_once_and_only_by_the_serving_generation() {
    let (monitor, _) = monitor();
    let monitor = Arc::new(monitor);
    let handlers = Arc::new(Handlers::default());
    let current = Arc::new(AtomicU64::new(1));
    let generation = |number| Observed {
        monitor: Arc::clone(&monitor),
        inner: Arc::clone(&handlers) as Arc<dyn Dispatch>,
        generation: Some((number, Arc::clone(&current))),
    };
    let (serving, other) = (generation(1), generation(2));
    let send = |from: &Observed, notice| {
        from.try_dispatch(Envelope::new(0, Mono::ZERO, Payload::Lifecycle(notice)))
            .is_ok()
    };
    let told = || std::mem::take(&mut *handlers.notices.lock().unwrap());
    monitor.begin();
    monitor.set_shards(0..1, false);

    // The first connection never comes up.
    assert!(send(&serving, lost(true)));
    assert_eq!(told(), []);

    monitor.ready(0, []);
    // A full dispatcher gets the news again.
    handlers.full.store(1, Ordering::Relaxed);
    assert!(!send(&serving, lost(true)));
    assert!(send(&serving, lost(true)));
    assert_eq!(told(), [lost(true)]);
    assert!(send(&serving, lost(true)));
    assert_eq!(told(), [], "an attempt that failed");
    assert_eq!(monitor.snapshot().shards()[0], ShardReadiness::Resuming);
    assert!(send(&serving, Lifecycle::SessionInvalidated));
    assert_eq!(told(), [Lifecycle::SessionInvalidated]);

    // A generation that does not serve yet has no news for the handlers.
    monitor.resumed(0);
    assert!(send(&other, lost(true)));
    assert!(send(&other, Lifecycle::SessionInvalidated));
    assert_eq!(told(), []);

    // The end of a shard is always told.
    assert!(send(&serving, lost(true)));
    assert!(send(&serving, lost(false)));
    assert_eq!(told(), [lost(true), lost(false)]);
}

#[tokio::test(start_paused = true)]
async fn a_client_serves_once_its_shards_are_ready() {
    let (monitor, _) = monitor();
    let monitor = Arc::new(monitor);
    monitor.serving().await; // not running: nothing to wait for
    let wait = || {
        let monitor = Arc::clone(&monitor);
        tokio::spawn(async move { monitor.serving().await })
    };
    let settle = async || {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    };
    monitor.begin();
    let waiting = wait();
    settle().await;
    monitor.set_shards(0..1, true);
    monitor.ready(0, [guild(1)]);
    monitor.handed_on(0);
    settle().await;
    assert!(!waiting.is_finished(), "guild 1 is missing");
    monitor.guild_arrived(0, guild(1));
    monitor.handed_on(0);
    waiting.await.unwrap();
    monitor.disconnected(0, true);
    monitor.serving().await; // it was ready before

    monitor.begin();
    let waiting = wait();
    settle().await;
    assert!(!waiting.is_finished());
    monitor.worker();
    waiting.await.unwrap();
}

#[test]
fn a_shard_offline_at_the_cut_over_is_not_shown_as_ready() {
    let (monitor, _) = monitor();
    monitor.begin();
    monitor.set_shards(0..1, true);
    monitor.ready(0, []);
    monitor.reshard(0..2, |shard| shard == 0);
    assert_eq!(
        monitor.snapshot().shards(),
        &[ShardReadiness::Ready, ShardReadiness::Resuming]
    );
    assert!(monitor.is_up(1), "its loss was not announced yet");
    monitor.resumed(1);
    assert_eq!(monitor.snapshot().shards()[1], ShardReadiness::Ready);
}

#[tokio::test(start_paused = true)]
async fn all_shards_are_ready_when_the_last_one_was_once() {
    let (monitor, clock) = monitor();
    let monitor = Arc::new(monitor);
    monitor.begin();
    monitor.set_shards(4..6, true);
    let waiting = tokio::spawn({
        let monitor = Arc::clone(&monitor);
        async move { monitor.all_ready().await }
    });
    let settle = async || {
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
    };
    settle().await;
    monitor.ready(4, []);
    monitor.handed_on(4);
    // Shard 4 drops out again; it was ready.
    monitor.disconnected(4, true);
    monitor.ready(5, [guild(1), guild(2)]);
    settle().await;
    assert!(!waiting.is_finished());
    monitor.handed_on(5);
    monitor.guild_arrived(5, guild(1));
    monitor.handed_on(5);
    settle().await;
    assert!(!waiting.is_finished(), "guild 2 is missing");

    // Nothing arrives any more: the wait for the guild ends by itself.
    clock.advance(GUILD_WAIT).await;
    settle().await;
    assert!(waiting.is_finished());
    assert_eq!(waiting.await.unwrap(), 2);
}
