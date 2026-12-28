//! The client's own metrics: the registry every subsystem reports to, and
//! the gauges read from the client's state when the metrics are rendered.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink, Registry};
use rda_base::time::Clock;
use rda_gateway::shard::close::FatalReason;
use rda_http::client::{Http, WeakHttp};

use super::{Client, Inner};
use crate::health::{DegradedReasons, HealthState, ShardReadiness};

/// The metrics state of a client.
#[derive(Debug)]
pub(super) struct ClientMetrics {
    pub(super) registry: Arc<Registry>,
    /// Whether `/metrics` is served on a non-loopback address.
    pub(super) public: bool,
    /// The REST client of the current run, for its invalid request count.
    http: Mutex<Option<WeakHttp>>,
    /// Whether the current run recorded a fatal reason.
    fatal: AtomicBool,
    /// The event executor of the current run, for its queue gauges.
    executor: Mutex<Option<crate::executor::Executor>>,
    /// The totals already added to the counters that follow counts kept
    /// elsewhere: the cache's evictions and the recorder's dropped
    /// entries.
    mirrored: Mirrored,
}

/// The totals already added to counters that follow a count kept
/// elsewhere (such as the cache's eviction counts), so each render adds
/// only what the count grew by.
#[derive(Debug, Default)]
struct Mirrored(Mutex<std::collections::HashMap<(&'static str, &'static str), u64>>);

impl Mirrored {
    /// Adds to the counter `name` with `labels` (none or one) what
    /// `total` grew by since the last call for the same series. A total
    /// below the last one (a count that started over) is added whole.
    fn advance(
        &self,
        registry: &Registry,
        name: &'static str,
        labels: &[&'static str],
        total: u64,
    ) {
        let key = (name, labels.first().copied().unwrap_or(""));
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let last = seen.insert(key, total).unwrap_or(0);
        let grown = total.checked_sub(last).unwrap_or(total);
        if grown > 0 {
            registry.add(name, labels, grown);
        } else if last == 0 {
            // Show the series at 0 before the count first grows.
            registry.add(name, labels, 0);
        }
    }
}

impl ClientMetrics {
    pub(super) fn new(public: bool, forward: Option<Arc<dyn MetricsSink>>) -> Self {
        let registry = match forward {
            Some(sink) => Registry::new().with_forward(sink),
            None => Registry::new(),
        };
        let registry = Arc::new(registry);
        registry.set(
            metrics::BUILD_INFO,
            &[env!("CARGO_PKG_VERSION"), &features()],
            1.0,
        );
        Self {
            registry,
            public,
            http: Mutex::new(None),
            fatal: AtomicBool::new(false),
            executor: Mutex::new(None),
            mirrored: Mirrored::default(),
        }
    }

    /// A run starts with `http`: remembers it and clears the fatal state
    /// of an earlier run.
    pub(super) fn start(&self, http: &Http) {
        self.set_http(Some(http.downgrade()));
        self.fatal.store(false, Ordering::Relaxed);
        self.registry
            .replace_gauge(metrics::FATAL_STATE, std::iter::empty::<(Vec<&str>, f64)>());
    }

    /// Remembers the REST client of the current run (`None` once it ends).
    pub(super) fn set_http(&self, http: Option<WeakHttp>) {
        *self.http.lock().unwrap_or_else(PoisonError::into_inner) = http;
    }

    /// Remembers the event executor of the current run (`None` once it
    /// ends).
    pub(super) fn set_executor(&self, executor: Option<crate::executor::Executor>) {
        *self.executor.lock().unwrap_or_else(PoisonError::into_inner) = executor;
    }

    /// Records that the client stopped for good, with a bounded `reason`.
    pub(super) fn fatal(&self, reason: &str) {
        self.fatal.store(true, Ordering::Relaxed);
        self.registry
            .replace_gauge(metrics::FATAL_STATE, [(vec![reason], 1.0)]);
    }

    /// Whether the current run recorded a fatal reason.
    pub(super) fn is_fatal(&self) -> bool {
        self.fatal.load(Ordering::Relaxed)
    }
}

/// The enabled crate features that change what a bot does, sorted and
/// comma-separated, for the `features` label of `rda_build_info`.
fn features() -> String {
    let features: [(&str, bool); 28] = [
        ("anyhow", cfg!(feature = "anyhow")),
        ("cache", cfg!(feature = "cache")),
        ("compress-zlib", cfg!(feature = "compress-zlib")),
        ("compress-zstd", cfg!(feature = "compress-zstd")),
        ("config-file", cfg!(feature = "config-file")),
        ("cron", cfg!(feature = "cron")),
        ("flows", cfg!(feature = "flows")),
        ("http-mode", cfg!(feature = "http-mode")),
        ("i18n", cfg!(feature = "i18n")),
        ("kafka", cfg!(feature = "kafka")),
        ("lavalink", cfg!(feature = "lavalink")),
        ("local-store", cfg!(feature = "local-store")),
        ("metrics-025", cfg!(feature = "metrics-025")),
        ("nats", cfg!(feature = "nats")),
        ("oauth", cfg!(feature = "oauth")),
        ("otel-033", cfg!(feature = "otel-033")),
        ("persist", cfg!(feature = "persist")),
        ("postgres", cfg!(feature = "postgres")),
        ("record", cfg!(feature = "record")),
        ("redis", cfg!(feature = "redis")),
        ("redis-broker", cfg!(feature = "redis-broker")),
        ("redis-cluster", cfg!(feature = "redis-cluster")),
        ("telemetry", cfg!(feature = "telemetry")),
        ("tls-aws-lc", cfg!(feature = "tls-aws-lc")),
        ("tls-ring", cfg!(feature = "tls-ring")),
        ("voice", cfg!(feature = "voice")),
        ("voice-receive", cfg!(feature = "voice-receive")),
        ("webhook-events", cfg!(feature = "webhook-events")),
    ];
    features
        .iter()
        .filter(|(_, enabled)| *enabled)
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(",")
}

/// The `reason` label of `rda_fatal_state` for a shard that stopped for
/// good.
pub(super) fn fatal_reason(reason: FatalReason) -> &'static str {
    match reason {
        FatalReason::TokenInvalid => "token_invalid",
        FatalReason::InvalidShard => "invalid_shard",
        FatalReason::ShardingRequired => "sharding_required",
        FatalReason::InvalidApiVersion => "invalid_api_version",
        FatalReason::InvalidIntents => "invalid_intents",
        FatalReason::DisallowedIntents => "disallowed_intents",
        FatalReason::SessionStartsExhausted { .. } => "session_starts_exhausted",
        _ => "other",
    }
}

/// Every shard state, as the `state` label of `rda_gateway_shard_status`.
const SHARD_STATES: [&str; 6] = [
    "connecting",
    "loading",
    "ready",
    "resuming",
    "backing_off",
    "disconnected",
];

impl Client {
    /// The registry the client's subsystems report their metrics to: the
    /// shards, the REST client, the event and interaction handlers, jobs
    /// and tasks. See [`rda::metrics`](crate::metrics) for the names.
    ///
    /// Report your own values under RDA's names to it, or read single
    /// values with [`Registry::value`]. [`metrics_text`](Self::metrics_text)
    /// renders everything, as the health server's `/metrics` endpoint
    /// does.
    pub fn metrics(&self) -> &Arc<Registry> {
        &self.inner.metrics.registry
    }

    /// Every metric of the client in the Prometheus text format: what
    /// the health server serves on `/metrics`.
    ///
    /// The gauges that describe the client's state are read first: shard
    /// states, the degraded modes, the clock skew, the memory pressure (on
    /// Linux), the REST client's invalid request count, the open handler
    /// circuit breakers, the cached entities and guilds per state, and the
    /// job queue
    /// (which reads the store, hence `async`; a store error leaves the
    /// job gauges at their last values). Counters and histograms are
    /// recorded as things happen, except `rda_cache_evictions_total`,
    /// which is brought up to the cache's own counts here.
    pub async fn metrics_text(&self) -> String {
        collect(&self.inner).await;
        self.inner.metrics.registry.render()
    }
}

/// The sink of the OTLP export `telemetry::init_with` set up, for a client
/// built without a sink of its own.
pub(super) fn telemetry_sink() -> Option<Arc<dyn MetricsSink>> {
    #[cfg(all(feature = "otel-033", not(target_arch = "wasm32")))]
    if let Some(sink) = crate::telemetry::meter_sink() {
        return Some(Arc::new(sink));
    }
    None
}

/// How often a client with a [metrics sink](super::ClientBuilder::metrics_sink)
/// reads the gauges that describe its state, so the sink receives them
/// without a `/metrics` scrape.
pub const METRICS_COLLECT_INTERVAL: Duration = Duration::from_secs(15);

/// Reads the state gauges every [`METRICS_COLLECT_INTERVAL`] until the
/// client is dropped, for the registry's forward sink.
pub(super) async fn collect_periodically(inner: Weak<Inner>, clock: Arc<dyn Clock>) {
    loop {
        clock
            .sleep_until(clock.mono() + METRICS_COLLECT_INTERVAL)
            .await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        collect(&inner).await;
    }
}

/// Starts the detector of clock jumps and runtime stalls, and reports each
/// stall: `rda_runtime_stall_seconds` and a warning in the log.
pub(super) fn watch_stalls(
    clock: &rda_rt::tokio::RealClock,
    tracker: &rda_rt::tokio::TaskTracker,
    registry: Arc<Registry>,
) {
    clock.watch_with(tracker, move |late| {
        registry.observe_duration(metrics::RUNTIME_STALL_SECONDS, &[], late);
        tracing::warn!(
            ?late,
            "the async runtime was blocked, so heartbeats and answers were late; a handler \
             probably did blocking work (files, a database, a long computation): move it into \
             `tokio::task::spawn_blocking` (on Windows, a computer waking up from standby looks \
             the same)"
        );
    });
}

/// Reads the state gauges into the registry.
async fn collect(inner: &Inner) {
    let registry = &inner.metrics.registry;
    let health = inner.health.snapshot();
    let shards: Vec<String> = (health.first_shard()..)
        .take(health.shards().len())
        .map(|shard| shard.to_string())
        .collect();
    registry.replace_gauge(
        metrics::GATEWAY_SHARD_STATUS,
        shards
            .iter()
            .zip(health.shards())
            .flat_map(|(shard, readiness)| {
                let current = state_name(*readiness);
                SHARD_STATES.iter().map(move |state| {
                    (
                        vec![shard.as_str(), *state],
                        f64::from(u8::from(*state == current)),
                    )
                })
            }),
    );
    let degraded = match health.state() {
        HealthState::Degraded(reasons) => *reasons,
        _ => DegradedReasons::empty(),
    };
    let all = DegradedReasons::all();
    registry.replace_gauge(
        metrics::DEGRADED_MODE,
        all.names().map(|mode| {
            let on = degraded.names().any(|active| active == mode);
            (vec![mode], f64::from(u8::from(on)))
        }),
    );
    #[cfg(feature = "record")]
    if let Some(recorder) = &inner.recorder {
        collect_recording(
            registry,
            recorder.is_active(),
            recorder.dropped(),
            &inner.metrics.mirrored,
        );
    }
    if let Some(skew) = inner.clock_skew.estimate() {
        registry.set(metrics::CLOCK_SKEW_SECONDS, &[], skew.as_secs_f64());
    }
    #[cfg(target_os = "linux")]
    if let Some(level) = super::memory::pressure_level() {
        registry.set(metrics::MEMORY_PRESSURE_LEVEL, &[], f64::from(level));
    }
    let http = inner
        .metrics
        .http
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(WeakHttp::upgrade);
    if let Some(http) = http {
        registry.set(
            metrics::REST_INVALID_REQUESTS_WINDOW,
            &[],
            f64::from(http.invalid_requests()),
        );
    }
    let executor = inner
        .metrics
        .executor
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .map(crate::executor::Executor::stats);
    if let Some(stats) = executor {
        #[allow(clippy::cast_precision_loss)]
        registry.set(metrics::EXECUTOR_ACTIVE_KEYS, &[], stats.active_keys as f64);
    }
    collect_waits(inner);
    // A breaker closes when its cooldown is over, not on an event, so the
    // gauge is read from the routes.
    let circuits = inner.router.circuits(inner.clock.mono());
    registry.replace_gauge(
        metrics::HANDLER_CIRCUIT_OPEN,
        circuits
            .iter()
            .map(|(handler, open)| (vec![handler.as_str()], f64::from(u8::from(*open)))),
    );
    #[cfg(feature = "cache")]
    if let Some(cache) = &inner.cache {
        collect_cache(registry, cache, &inner.metrics.mirrored);
    }
    if let Ok(jobs) = inner.router.states().get::<crate::jobs::Jobs>() {
        for queue in jobs.queue_names() {
            let Ok(stats) = jobs.queue_stats(queue).await else {
                continue;
            };
            #[allow(clippy::cast_precision_loss)]
            for (name, value) in [
                (metrics::JOBS_DUE, stats.due),
                (metrics::JOBS_RUNNING, stats.running),
                (metrics::JOBS_DEAD, stats.dead),
            ] {
                registry.set(name, &[queue], value as f64);
            }
        }
    }
}

/// The open waits (for components, modals and events) and Views, and the
/// waits refused because too many were open.
fn collect_waits(inner: &Inner) {
    let (mut open, mut rejected) = inner
        .router
        .states()
        .get::<crate::event::EventWaiters>()
        .map_or((0, 0), |waiters| waiters.counts());
    let mut views = 0;
    if let Some(found) = crate::interaction::background::components_of(&inner.router.states()) {
        open += found.waiters.len();
        rejected += found.waiters.rejected();
        views = found.views.len();
    }
    let registry = &inner.metrics.registry;
    #[allow(clippy::cast_precision_loss)]
    for (name, value) in [
        (metrics::COLLECTORS_ACTIVE, open),
        (metrics::VIEWS_ACTIVE, views),
    ] {
        registry.set(name, &[], value as f64);
    }
    inner
        .metrics
        .mirrored
        .advance(registry, metrics::COLLECTORS_REJECTED_TOTAL, &[], rejected);
}

/// The `state` label of a shard's readiness.
fn state_name(readiness: ShardReadiness) -> &'static str {
    match readiness {
        ShardReadiness::Connecting => "connecting",
        ShardReadiness::Loading { .. } => "loading",
        ShardReadiness::Ready => "ready",
        ShardReadiness::Resuming => "resuming",
        ShardReadiness::BackingOff => "backing_off",
        _ => "disconnected",
    }
}

/// Sets `rda_recording_active` from whether the recorder still writes,
/// and brings the counter `rda_recording_dropped_total` up to the
/// recorder's `dropped` count.
#[cfg(feature = "record")]
fn collect_recording(registry: &Registry, active: bool, dropped: u64, mirrored: &Mirrored) {
    registry.set(metrics::RECORDING_ACTIVE, &[], f64::from(u8::from(active)));
    mirrored.advance(registry, metrics::RECORDING_DROPPED_TOTAL, &[], dropped);
}

/// Every guild cache state, as the `state` label of `rda_cache_guilds`.
#[cfg(feature = "cache")]
const GUILD_STATES: [(rda_cache::GuildCacheState, &str); 6] = {
    use rda_cache::GuildCacheState as S;
    [
        (S::Loading, "loading"),
        (S::Ready, "ready"),
        (S::Stale, "stale"),
        (S::Suspect, "suspect"),
        (S::Unavailable, "unavailable"),
        (S::Partial, "partial"),
    ]
};

/// Sets `rda_cache_entities` per resource from the cache's counts,
/// `rda_cache_guilds` per guild state and, with the `memstats` feature,
/// `rda_cache_bytes_estimate` per resource, and brings
/// `rda_cache_evictions_total` up to the cache's eviction counts.
#[cfg(feature = "cache")]
fn collect_cache(registry: &Registry, cache: &rda_cache::Cache, evictions: &Mirrored) {
    let stats = &cache.stats();
    #[allow(clippy::cast_precision_loss)]
    for (state, label) in GUILD_STATES {
        registry.set(
            metrics::CACHE_GUILDS,
            &[label],
            stats.guilds_in(state) as f64,
        );
    }
    for &resource in rda_cache::CacheResource::ALL {
        evictions.advance(
            registry,
            metrics::CACHE_EVICTIONS_TOTAL,
            &[resource_label(resource)],
            cache.evictions(resource),
        );
    }
    #[cfg(feature = "memstats")]
    for (resource, bytes) in stats.bytes_by_resource() {
        #[allow(clippy::cast_precision_loss)]
        registry.set(
            metrics::CACHE_BYTES_ESTIMATE,
            &[resource_label(resource)],
            bytes as f64,
        );
    }
    let resources = [
        ("guild", stats.guilds),
        ("channel", stats.channels),
        ("role", stats.roles),
        ("emoji", stats.emojis),
        ("sticker", stats.stickers),
        ("stage_instance", stats.stage_instances),
        ("scheduled_event", stats.scheduled_events),
        ("thread", stats.threads),
        ("thread_member", stats.thread_members),
        ("member", stats.members),
        ("user", stats.users),
        ("voice_state", stats.voice_states),
        ("presence", stats.presences),
        ("ban", stats.bans),
        ("invite", stats.invites),
        ("entitlement", stats.entitlements),
        ("subscription", stats.subscriptions),
        ("dm_channel", stats.dm_channels),
        ("message", stats.messages),
        ("soundboard_sound", stats.soundboard_sounds),
        ("automod_rule", stats.automod_rules),
        ("integration", stats.integrations),
    ];
    #[allow(clippy::cast_precision_loss)]
    for (resource, count) in resources {
        registry.set(metrics::CACHE_ENTITIES, &[resource], count as f64);
    }
}

/// The `resource` label of a cache resource, as `rda_cache_entities` uses
/// it (singular).
#[cfg(feature = "cache")]
fn resource_label(resource: rda_cache::CacheResource) -> &'static str {
    use rda_cache::CacheResource as R;
    match resource {
        R::Guilds => "guild",
        R::Channels => "channel",
        R::Roles => "role",
        R::Threads => "thread",
        R::ThreadMembers => "thread_member",
        R::Members => "member",
        R::Users => "user",
        R::Emojis => "emoji",
        R::Stickers => "sticker",
        R::StageInstances => "stage_instance",
        R::ScheduledEvents => "scheduled_event",
        R::Entitlements => "entitlement",
        R::Subscriptions => "subscription",
        R::SoundboardSounds => "soundboard_sound",
        R::AutoModerationRules => "automod_rule",
        R::Integrations => "integration",
        R::Presences => "presence",
        R::VoiceStates => "voice_state",
        R::Bans => "ban",
        R::Invites => "invite",
        R::DmChannels => "dm_channel",
        R::Messages => "message",
        // A resource added later keeps its own name.
        other => other.name(),
    }
}

#[cfg(test)]
mod forward_tests {
    use super::*;

    #[test]
    fn the_features_are_named_in_order() {
        let features = features();
        let names: Vec<&str> = features.split(',').collect();
        assert!(names.is_sorted(), "{features}");
        #[cfg(feature = "postgres")]
        assert!(names.contains(&"postgres"), "{features}");
    }

    #[test]
    fn a_metrics_sink_receives_what_the_registry_records() {
        let exported = Arc::new(Registry::new());
        let client = ClientMetrics::new(false, Some(exported.clone()));
        let version = env!("CARGO_PKG_VERSION");
        let features = features();
        assert_eq!(
            exported.value(metrics::BUILD_INFO, &[version, &features]),
            Some(1.0)
        );
        client.fatal("token_invalid");
        assert_eq!(
            exported.value(metrics::FATAL_STATE, &["token_invalid"]),
            Some(1.0)
        );
        client
            .registry
            .replace_gauge(metrics::FATAL_STATE, std::iter::empty::<(Vec<&str>, f64)>());
        assert_eq!(
            exported.value(metrics::FATAL_STATE, &["token_invalid"]),
            Some(0.0)
        );
        assert!(ClientMetrics::new(false, None).registry.forward().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_blocked_runtime_is_reported() {
        let clock = rda_rt::tokio::RealClock::new();
        let tracker = rda_rt::tokio::TaskTracker::new();
        let registry = Arc::new(Registry::new());
        watch_stalls(&clock, &tracker, Arc::clone(&registry));
        let stalls = || registry.value(metrics::RUNTIME_STALL_SECONDS, &[]);
        clock.sleep(Duration::from_millis(1500)).await;
        assert_eq!(stalls(), None);
        // The tick due at 2 s runs at 7.5 s.
        tokio::time::advance(Duration::from_secs(6)).await;
        clock.sleep(Duration::from_millis(100)).await;
        assert_eq!(stalls(), Some(1.0), "one stall");
        let text = registry.render();
        assert!(
            text.contains("rda_runtime_stall_seconds_sum 5.5\n"),
            "{text}"
        );
        tracker.cancellation().cancel();
    }
}

#[cfg(all(test, feature = "cache"))]
mod tests {
    use rda_model::gateway::{DispatchEvent, EventKind};

    use super::*;

    #[test]
    fn cache_gauges_follow_the_cache() {
        let cache = rda_cache::Cache::new();
        let mut data = br#"{"id":"1","unavailable":true}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut data).unwrap());
        let registry = Registry::new();
        collect_cache(&registry, &cache, &Mirrored::default());
        assert_eq!(
            registry.value(metrics::CACHE_ENTITIES, &["guild"]),
            Some(1.0)
        );
        assert_eq!(
            registry.value(metrics::CACHE_ENTITIES, &["member"]),
            Some(0.0)
        );
        #[cfg(feature = "memstats")]
        {
            use rda_cache::CacheResource;
            #[allow(clippy::cast_precision_loss)]
            let guild = CacheResource::Guilds.entry_bytes() as f64;
            assert_eq!(
                registry.value(metrics::CACHE_BYTES_ESTIMATE, &["guild"]),
                Some(guild)
            );
            // Both gauges use the same labels.
            for &resource in CacheResource::ALL {
                let label = resource_label(resource);
                assert!(
                    registry.value(metrics::CACHE_ENTITIES, &[label]).is_some(),
                    "{label}"
                );
            }
        }
    }

    fn create(id: u64) -> DispatchEvent {
        let mut data = format!(
            r#"{{"id":"{id}","channel_id":"2","type":0,"content":"Hallo","timestamp":"2017-07-11T17:27:07.299000+00:00","edited_timestamp":null,"flags":0,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"components":[],"pinned":false,"author":{{"id":"3","username":"Mason","discriminator":"0","global_name":null,"avatar":null}}}}"#
        )
        .into_bytes();
        DispatchEvent::from_json(EventKind::MessageCreate, &mut data).unwrap()
    }

    #[test]
    fn cache_guilds_count_each_state() {
        let cache = rda_cache::Cache::new();
        let mut data = br#"{"id":"1","unavailable":true}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut data).unwrap());
        let registry = Registry::new();
        let evictions = Mirrored::default();
        collect_cache(&registry, &cache, &evictions);
        let guilds = |state| registry.value(metrics::CACHE_GUILDS, &[state]);
        assert_eq!(guilds("unavailable"), Some(1.0));
        assert_eq!(guilds("suspect"), Some(0.0));
        assert_eq!(guilds("partial"), Some(0.0));

        // The gauge moves with the guild: it is set, not added to.
        cache.mark_suspect(rda_model::id::GuildId::new(1).unwrap());
        cache.mark_for_refetch(rda_model::id::GuildId::new(9).unwrap());
        collect_cache(&registry, &cache, &evictions);
        assert_eq!(guilds("unavailable"), Some(0.0));
        assert_eq!(guilds("suspect"), Some(2.0));
    }

    #[test]
    fn cache_evictions_add_only_what_is_new() {
        let cache = rda_cache::Cache::with_policy(
            rda_cache::CachePolicy::default().messages(rda_cache::MessagePolicy::lru(2)),
        );
        let registry = Registry::new();
        let evictions = Mirrored::default();
        let evicted = || registry.value(metrics::CACHE_EVICTIONS_TOTAL, &["message"]);
        collect_cache(&registry, &cache, &evictions);
        assert_eq!(evicted(), Some(0.0), "listed before the first eviction");
        for id in 10..15 {
            cache.apply(&create(id));
        }
        collect_cache(&registry, &cache, &evictions);
        assert_eq!(evicted(), Some(3.0));
        // A render without new evictions adds nothing.
        collect_cache(&registry, &cache, &evictions);
        assert_eq!(evicted(), Some(3.0));
        cache.apply(&create(15));
        collect_cache(&registry, &cache, &evictions);
        assert_eq!(evicted(), Some(4.0));
        assert_eq!(
            registry.value(metrics::CACHE_EVICTIONS_TOTAL, &["member"]),
            Some(0.0)
        );
    }
}

#[cfg(all(test, feature = "record"))]
mod record_tests {
    use super::*;

    #[test]
    fn dropped_recording_entries_are_exported_as_a_growing_counter() {
        let registry = Registry::new();
        let mirrored = Mirrored::default();
        let dropped = || registry.value(metrics::RECORDING_DROPPED_TOTAL, &[]);
        collect_recording(&registry, true, 0, &mirrored);
        assert_eq!(dropped(), Some(0.0), "exported before the first drop");
        assert_eq!(registry.value(metrics::RECORDING_ACTIVE, &[]), Some(1.0));
        collect_recording(&registry, true, 5, &mirrored);
        assert_eq!(dropped(), Some(5.0));
        collect_recording(&registry, false, 5, &mirrored);
        assert_eq!(dropped(), Some(5.0), "no growth, nothing added");
        assert_eq!(registry.value(metrics::RECORDING_ACTIVE, &[]), Some(0.0));
        collect_recording(&registry, false, 7, &mirrored);
        assert_eq!(dropped(), Some(7.0));
        assert!(
            registry
                .render()
                .contains("rda_recording_dropped_total 7\n"),
            "{}",
            registry.render()
        );
    }
}
