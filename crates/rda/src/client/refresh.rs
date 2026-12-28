//! Repairing suspect guilds: the client fetches every guild the cache
//! marked [`Suspect`](GuildCacheState::Suspect) again over REST until it
//! is [`Partial`](GuildCacheState::Partial).
//!
//! A guild is marked suspect when applying an event to it panicked, so its
//! cached data may be torn. Nothing else repairs it before the next
//! `GUILD_CREATE` (a new session), which may be days away. Guilds that are
//! `Loading` or `Stale` after a `READY` are left alone: their
//! `GUILD_CREATE` is on its way, and fetching them as well would cost a
//! burst of requests on every start.
//!
//! Pacing: one refresh of a guild is up to five `GET` requests sent back to
//! back ([`refresh_guild`]), which together form one copy of the guild.
//! Refreshes of one guild start at least [`INTERVAL`] apart (counted from
//! the end of the previous one), at most [`CONCURRENCY`] guilds are fetched
//! at a time, and a failed refresh backs off exponentially up to
//! [`MAX_BACKOFF`]. The requests are not spread over four seconds: the
//! wider the window the copy is taken in, the likelier an event changes the
//! guild meanwhile and the refresh only fills gaps.
//!
//! A guild that stays suspect although its refreshes succeed is fetched
//! again [`QUICK_REPEATS`] times at that pace and then more and more
//! rarely, also up to [`MAX_BACKOFF`]: a member model that panics for the
//! guild's data does so every time.
//!
//! A guild the bot is no longer in (Discord answers `Unknown Guild`, see
//! [`RefreshError::Gone`]) is removed from the cache and not fetched again:
//! a `GUILD_DELETE` that did not parse would otherwise leave it suspect,
//! and fetched every minute, for good. The gateway pipeline announces the
//! removal with a `GUILD_DELETE` of its own, so everything that reacts to
//! the bot leaving a guild sees it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rda_base::metrics;
use rda_base::time::{Clock, Mono};
use rda_cache::{Cache, GuildCacheState};
use rda_http::client::Http;
use rda_model::id::GuildId;

use crate::helpers::{RefreshError, refresh_guild};

/// How long a guild waits between two refreshes, and how often the task
/// looks for newly marked guilds.
pub(crate) const INTERVAL: Duration = Duration::from_secs(1);

/// The longest wait after failed refreshes.
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// How many guilds are fetched at the same time.
pub(crate) const CONCURRENCY: usize = 2;

/// How many refreshes that succeeded without repairing the guild are
/// followed by another one after [`INTERVAL`]: an event that changed the
/// guild while it was fetched is the usual reason.
const QUICK_REPEATS: u32 = 3;

/// A guild waiting for its next refresh.
#[derive(Debug)]
struct Pending {
    /// When the next refresh may start.
    due: Mono,
    /// Failed refreshes in a row.
    failures: u32,
    /// Refreshes that succeeded so far; the guild is still suspect.
    fetched: u32,
    /// Whether a refresh of it is in flight.
    running: bool,
}

/// One refresh in flight, resolving to its guild and result.
type Attempt = Pin<Box<dyn Future<Output = (GuildId, Result<(), RefreshError>)> + Send>>;

/// The wait after `failures` failed refreshes in a row: [`INTERVAL`]
/// doubled per failure, at most [`MAX_BACKOFF`].
fn backoff(failures: u32) -> Duration {
    let factor = 1u32 << failures.min(16);
    INTERVAL.saturating_mul(factor).min(MAX_BACKOFF)
}

/// Refreshes suspect guilds of `cache` over `http` until the future is
/// dropped (the client cancels it on shutdown, which also drops the
/// refreshes in flight).
pub(crate) async fn run(cache: Arc<Cache>, http: Http, clock: Arc<dyn Clock>) {
    let mut seen = 0;
    let mut pending: HashMap<GuildId, Pending> = HashMap::new();
    let mut running: Vec<Attempt> = Vec::new();
    loop {
        let now = clock.mono();
        let marks = cache.suspect_marks();
        if marks != seen {
            seen = marks;
            for guild in cache.guilds_in_state(GuildCacheState::Suspect) {
                pending.entry(guild).or_insert_with(|| {
                    tracing::info!(guild = guild.get(), "refreshing a suspect guild over REST");
                    Pending {
                        due: now,
                        failures: 0,
                        fetched: 0,
                        running: false,
                    }
                });
            }
        }
        // A guild that is no longer suspect needs nothing more: it is
        // `Partial` (REST cannot restore more, and events keep its
        // structure current), `Ready` after a `GUILD_CREATE`, or removed.
        pending.retain(|guild, entry| {
            if entry.running {
                return true;
            }
            let state = cache.guild(*guild).map(|cached| cached.state());
            if state == Some(GuildCacheState::Suspect) {
                return true;
            }
            tracing::info!(
                guild = guild.get(),
                ?state,
                "suspect guild repaired or gone"
            );
            false
        });
        for (guild, entry) in &mut pending {
            if running.len() >= CONCURRENCY {
                break;
            }
            if entry.running || entry.due > now {
                continue;
            }
            entry.running = true;
            let (guild, http, cache) = (*guild, http.clone(), Arc::clone(&cache));
            running.push(Box::pin(async move {
                (guild, refresh_guild(&http, &cache, guild).await)
            }));
        }
        // With every slot taken, a guild that is due already waits for a
        // refresh to finish, not for the clock.
        let wake = if running.len() >= CONCURRENCY {
            now + INTERVAL
        } else {
            pending
                .values()
                .filter(|entry| !entry.running)
                .map(|entry| entry.due)
                .fold(now + INTERVAL, Mono::min)
        };
        tokio::select! {
            (guild, result) = next_done(&mut running), if !running.is_empty() => {
                let now = clock.mono();
                if let Some(entry) = pending.get_mut(&guild) {
                    entry.running = false;
                    let outcome = match result {
                        Ok(()) => {
                            entry.failures = 0;
                            entry.due = now + backoff(entry.fetched.saturating_sub(QUICK_REPEATS));
                            entry.fetched = entry.fetched.saturating_add(1);
                            tracing::debug!(guild = guild.get(), "suspect guild fetched");
                            "fetched"
                        }
                        Err(error) if error.is_gone() => {
                            // Its removal is queued for the guild's writer,
                            // after which the guild drops out of `pending`.
                            // Should the removal be skipped (events changed
                            // the guild meanwhile) and the guild still be
                            // suspect, it is tried again after the longest
                            // wait.
                            entry.failures = 0;
                            entry.due = now + MAX_BACKOFF;
                            tracing::info!(
                                guild = guild.get(),
                                "the bot is no longer in a suspect guild; removing it from the cache: {error}"
                            );
                            "gone"
                        }
                        Err(error) => {
                            entry.failures = entry.failures.saturating_add(1);
                            let wait = backoff(entry.failures);
                            entry.due = now + wait;
                            tracing::warn!(
                                guild = guild.get(),
                                failures = entry.failures,
                                retry_in = ?wait,
                                "refreshing a suspect guild failed: {error}"
                            );
                            "failed"
                        }
                    };
                    crate::observe::count_with(&http, metrics::CACHE_REFRESH_TOTAL, &[outcome]);
                }
            }
            () = clock.sleep_until(wake) => {}
        }
    }
}

/// The next refresh of `running` to finish, removed from it. Pending
/// forever while `running` is empty.
fn next_done(
    running: &mut Vec<Attempt>,
) -> impl Future<Output = (GuildId, Result<(), RefreshError>)> + '_ {
    std::future::poll_fn(move |context| {
        for index in 0..running.len() {
            if let Poll::Ready(done) = running[index].as_mut().poll(context) {
                drop(running.swap_remove(index));
                return Poll::Ready(done);
            }
        }
        Poll::Pending
    })
}

#[cfg(test)]
mod tests {
    use rda_base::metrics::Registry;
    use rda_base::time::Wall;
    use rda_http::route::Method;
    use rda_model::gateway::{DispatchEvent, EventKind};
    use rda_model::secret::Token;
    use rda_rt::test::TestClock;
    use rda_rt::tokio::{Cancellation, TaskTracker, TokioRuntime};
    use rda_test::mock::{MockDiscord, MockResponse};

    use super::*;

    const GUILD: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");
    const READY: &str = r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{"id":"197038439483310086","unavailable":true}],"user":{"id":"80351110224678912","username":"bot","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#;
    const MEMBER: &str = r#"{"user":{"id":"80351110224678912","username":"bot","discriminator":"0"},"roles":[],"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":false,"mute":false,"flags":0,"pending":false}"#;

    fn guild() -> GuildId {
        GuildId::new(197_038_439_483_310_086).unwrap()
    }

    fn apply(cache: &Cache, kind: EventKind, json: &str) {
        cache.apply(&DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap());
    }

    /// A fake Discord that answers every refresh request, and a cache with
    /// the guild `Ready`.
    fn setup() -> (MockDiscord, Arc<Cache>) {
        let discord = MockDiscord::new();
        let ok = |body: &str| MockResponse::json(200, body.to_owned());
        discord.respond_always(Method::Get, "/guilds/{guild_id}", ok(GUILD));
        discord.respond_always(Method::Get, "/guilds/{guild_id}/channels", ok("[]"));
        discord.respond_always(
            Method::Get,
            "/guilds/{guild_id}/threads/active",
            ok(r#"{"threads":[],"members":[]}"#),
        );
        discord.respond_always(
            Method::Get,
            "/guilds/{guild_id}/members/{user_id}",
            ok(MEMBER),
        );
        discord.respond_always(
            Method::Get,
            "/guilds/{guild_id}/voice-states/@me",
            MockResponse::error(404, 10065, "Unknown Voice State"),
        );
        let cache = Arc::new(Cache::new());
        apply(&cache, EventKind::Ready, READY);
        apply(&cache, EventKind::GuildCreate, GUILD);
        (discord, cache)
    }

    /// Starts the refresher; returns the clock, the metrics and the
    /// cancellation that stops it.
    fn start(
        discord: &MockDiscord,
        cache: &Arc<Cache>,
    ) -> (TestClock, Arc<Registry>, Cancellation) {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
            .transport(discord.transport())
            .build(&runtime, Arc::new(clock.clone()))
            .unwrap();
        let registry = Arc::new(Registry::new());
        http.attach_metrics(Arc::clone(&registry) as _);
        let stop = Cancellation::new();
        let refresher = run(Arc::clone(cache), http, Arc::new(clock.clone()));
        let cancellation = stop.clone();
        drop(tokio::spawn(async move {
            cancellation.run_until_cancelled(refresher).await;
        }));
        (clock, registry, stop)
    }

    /// Lets the spawned tasks run without moving time.
    async fn settle() {
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
    }

    fn state(cache: &Cache) -> GuildCacheState {
        cache.guild(guild()).unwrap().state()
    }

    fn counted(registry: &Registry, outcome: &str) -> f64 {
        registry
            .value(metrics::CACHE_REFRESH_TOTAL, &[outcome])
            .unwrap_or(0.0)
    }

    #[tokio::test(start_paused = true)]
    async fn a_suspect_guild_is_fetched_until_partial() {
        let (discord, cache) = setup();
        let (clock, registry, _stop) = start(&discord, &cache);
        cache.mark_suspect(guild());
        settle().await;
        assert_eq!(discord.calls().len(), 5);
        // The guild's writer runs the refresh between events.
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Partial);
        assert_eq!(counted(&registry, "fetched"), 1.0);
        clock.advance(Duration::from_secs(10)).await;
        settle().await;
        assert_eq!(
            discord.calls().len(),
            5,
            "a partial guild is not fetched again"
        );
        // A later GUILD_CREATE completes it.
        apply(&cache, EventKind::GuildCreate, GUILD);
        assert_eq!(state(&cache), GuildCacheState::Ready);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refresh_that_raced_an_event_is_repeated_a_second_later() {
        let (discord, cache) = setup();
        let (clock, _registry, _stop) = start(&discord, &cache);
        cache.mark_suspect(guild());
        settle().await;
        assert_eq!(discord.calls().len(), 5);
        // An event changes the guild before the refresh runs: the REST copy
        // may be older, so it only fills gaps and the guild stays suspect.
        apply(
            &cache,
            EventKind::ChannelCreate,
            r#"{"id":"9","guild_id":"197038439483310086","type":0,"name":"new","position":0,"flags":0}"#,
        );
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Suspect);
        clock.advance(Duration::from_millis(900)).await;
        settle().await;
        assert_eq!(discord.calls().len(), 5, "refreshes are a second apart");
        clock.advance(Duration::from_millis(200)).await;
        settle().await;
        assert_eq!(discord.calls().len(), 10);
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Partial);
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_no_refresh_repairs_is_fetched_more_and_more_rarely() {
        let (discord, cache) = setup();
        let (clock, _registry, _stop) = start(&discord, &cache);
        cache.mark_suspect(guild());
        settle().await;
        // The refreshes are never applied, as when a member model panics
        // for the bot's own member in this guild.
        let mut fetched = Vec::new();
        for _ in 0..600 {
            clock.advance(INTERVAL).await;
            settle().await;
            fetched.push(discord.calls().len() / 5);
        }
        assert_eq!(fetched[2], 4, "the first ones follow at once");
        // 2 + 4 + 8 + 16 + 32 seconds, then one a minute.
        assert!((16..=20).contains(&fetched[599]), "{}", fetched[599]);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_refreshes_back_off_and_a_removed_guild_is_dropped() {
        let (discord, cache) = setup();
        // A missing permission on one of the guild's requests: the bot is
        // still in the guild, so it is kept and tried again.
        for _ in 0..2 {
            discord.respond(
                Method::Get,
                "/guilds/{guild_id}/channels",
                MockResponse::error(403, 50001, "Missing Access"),
            );
        }
        let (clock, registry, _stop) = start(&discord, &cache);
        cache.mark_suspect(guild());
        settle().await;
        assert_eq!(discord.calls().len(), 2);
        clock.advance(Duration::from_millis(1900)).await;
        settle().await;
        assert_eq!(
            discord.calls().len(),
            2,
            "two seconds after the first failure"
        );
        clock.advance(Duration::from_millis(200)).await;
        settle().await;
        assert_eq!(discord.calls().len(), 4);
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Suspect);
        clock.advance(Duration::from_millis(3900)).await;
        settle().await;
        assert_eq!(
            discord.calls().len(),
            4,
            "four seconds after the second failure"
        );
        clock.advance(Duration::from_millis(200)).await;
        settle().await;
        assert_eq!(discord.calls().len(), 9);
        assert_eq!(counted(&registry, "failed"), 2.0);
        assert_eq!(counted(&registry, "fetched"), 1.0);
        assert_eq!(counted(&registry, "gone"), 0.0);
        // The bot left before the refresh ran: nothing more to fetch.
        apply(
            &cache,
            EventKind::GuildDelete,
            r#"{"id":"197038439483310086"}"#,
        );
        cache.run_commands(0);
        clock.advance(Duration::from_secs(10)).await;
        settle().await;
        assert_eq!(discord.calls().len(), 9);
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_the_bot_left_is_removed_and_not_fetched_again() {
        let (discord, cache) = setup();
        discord.respond(
            Method::Get,
            "/guilds/{guild_id}",
            MockResponse::error(404, 10004, "Unknown Guild"),
        );
        let (clock, registry, _stop) = start(&discord, &cache);
        // The bot was removed, but the `GUILD_DELETE` saying so was lost.
        lose(
            &cache,
            "GUILD_DELETE",
            r#"{"id":"197038439483310086","unavailable":"no"}"#,
        );
        assert_eq!(state(&cache), GuildCacheState::Suspect);
        settle().await;
        assert_eq!(discord.calls().len(), 1);
        assert_eq!(counted(&registry, "gone"), 1.0);
        // The guild's writer removes it.
        cache.run_commands(0);
        assert!(cache.guild(guild()).is_none());
        clock.advance(MAX_BACKOFF * 2).await;
        settle().await;
        assert_eq!(discord.calls().len(), 1, "a removed guild is not fetched");
        assert_eq!(counted(&registry, "failed"), 0.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_guild_create_of_a_guild_left_meanwhile_is_removed() {
        let (discord, _) = setup();
        discord.respond(
            Method::Get,
            "/guilds/{guild_id}",
            MockResponse::error(403, 50001, "Missing Access"),
        );
        let cache = Arc::new(Cache::new());
        let ready = READY.replace(r#"{"id":"197038439483310086","unavailable":true}"#, "");
        apply(&cache, EventKind::Ready, &ready);
        let (_clock, registry, _stop) = start(&discord, &cache);
        lose(
            &cache,
            "GUILD_CREATE",
            r#"{"id":"197038439483310086","roles":1}"#,
        );
        settle().await;
        assert_eq!(discord.calls().len(), 1);
        cache.run_commands(0);
        assert!(cache.guild(guild()).is_none());
        assert_eq!(counted(&registry, "gone"), 1.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_the_bot_was_added_back_to_meanwhile_is_kept() {
        let (discord, cache) = setup();
        discord.respond(
            Method::Get,
            "/guilds/{guild_id}",
            MockResponse::error(404, 10004, "Unknown Guild"),
        );
        let (clock, registry, _stop) = start(&discord, &cache);
        cache.mark_suspect(guild());
        settle().await;
        assert_eq!(discord.calls().len(), 1);
        assert_eq!(counted(&registry, "gone"), 1.0);
        // The bot is added back before the removal runs.
        apply(&cache, EventKind::GuildCreate, GUILD);
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Ready);
        assert_eq!(
            cache.guild(guild()).unwrap().structure().name(),
            "Discord Testers"
        );
        clock.advance(MAX_BACKOFF * 2).await;
        settle().await;
        assert_eq!(discord.calls().len(), 1, "a ready guild is not fetched");
    }

    /// Hands each event to the health monitor, as the client does.
    struct Observe(Arc<crate::health::HealthMonitor>);

    impl rda_gateway::dispatch::Dispatch for Observe {
        fn try_dispatch(
            &self,
            envelope: rda_gateway::dispatch::Envelope,
        ) -> Result<(), rda_gateway::dispatch::Overflow> {
            self.0.observe(&envelope);
            Ok(())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_found_gone_reaches_everything_a_guild_delete_reaches() {
        use crate::health::ShardReadiness;
        use crate::interaction::guild_state::{GuildStateEviction, GuildValues};
        use std::sync::atomic::{AtomicU32, Ordering};

        let (discord, cache) = setup();
        // Only being a member is needed for this request.
        discord.respond(
            Method::Get,
            "/guilds/{guild_id}",
            MockResponse::error(403, 50001, "Missing Access"),
        );
        let (clock, registry, _stop) = start(&discord, &cache);
        // The shard waits for the guild READY listed, and a handler keeps a
        // value for it.
        let health = Arc::new(crate::health::HealthMonitor::new(Arc::new(clock.clone())));
        health.begin();
        health.set_shards(0..1, true);
        health.ready(0, [guild()]);
        let mut states = crate::interaction::ctx::States::default();
        states.insert(GuildValues::default());
        let values = states.get::<GuildValues>().unwrap();
        values
            .get_or_default::<AtomicU32>(guild())
            .fetch_add(5, Ordering::Relaxed);
        let (_frames, receiver) = tokio::sync::mpsc::channel(1);
        let pipeline = Cancellation::new();
        let dispatch = GuildStateEviction {
            values: states.get::<GuildValues>().unwrap(),
            inner: Arc::new(Observe(Arc::clone(&health))),
        };
        drop(tokio::spawn(rda_gateway::pipeline::process::run(
            0,
            receiver,
            Arc::new(dispatch),
            rda_gateway::pipeline::process::Stages::new().cache(Arc::clone(&cache)),
            Arc::new(clock.clone()),
            pipeline.clone(),
        )));

        // The bot was removed, but the `GUILD_DELETE` saying so was lost.
        lose(
            &cache,
            "GUILD_DELETE",
            r#"{"id":"197038439483310086","unavailable":"no"}"#,
        );
        settle().await;
        assert_eq!(discord.calls().len(), 1);
        assert_eq!(counted(&registry, "gone"), 1.0);
        // The processing task runs the removal on its next tick and
        // announces it as a `GUILD_DELETE`.
        clock.advance(Duration::from_millis(250)).await;
        settle().await;
        assert!(cache.guild(guild()).is_none());
        assert_eq!(
            health.snapshot().shards(),
            &[ShardReadiness::Ready],
            "the guild no longer holds the shard back"
        );
        assert_eq!(
            values
                .get_or_default::<AtomicU32>(guild())
                .load(Ordering::Relaxed),
            0,
            "the guild's values were dropped"
        );
        pipeline.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_create_refilled_over_rest_counts_for_readiness() {
        use crate::health::ShardReadiness;

        let (discord, _) = setup();
        let cache = Arc::new(Cache::new());
        apply(&cache, EventKind::Ready, READY);
        let (clock, _registry, _stop) = start(&discord, &cache);
        // The shard waits for the guild READY listed.
        let health = Arc::new(crate::health::HealthMonitor::new(Arc::new(clock.clone())));
        health.begin();
        health.set_shards(0..1, true);
        health.ready(0, [guild()]);
        let (_frames, receiver) = tokio::sync::mpsc::channel(1);
        let pipeline = Cancellation::new();
        drop(tokio::spawn(rda_gateway::pipeline::process::run(
            0,
            receiver,
            Arc::new(Observe(Arc::clone(&health))),
            rda_gateway::pipeline::process::Stages::new().cache(Arc::clone(&cache)),
            Arc::new(clock.clone()),
            pipeline.clone(),
        )));

        // The guild's GUILD_CREATE does not parse; the refresher fetches
        // the guild instead.
        lose(
            &cache,
            "GUILD_CREATE",
            r#"{"id":"197038439483310086","name":["not","a","name"]}"#,
        );
        clock.advance(INTERVAL).await;
        settle().await;
        assert_eq!(discord.calls().len(), 5);
        // The processing task runs the refresh on its next tick.
        clock.advance(Duration::from_millis(250)).await;
        settle().await;
        assert_eq!(state(&cache), GuildCacheState::Partial);
        assert_eq!(
            health.snapshot().shards(),
            &[ShardReadiness::Ready],
            "the refilled guild arrived, long before the guild wait ends"
        );
        pipeline.cancel();
    }

    /// Runs the dispatch frame of event `kind` with payload `data` through
    /// the pipeline's handling of events that do not parse.
    fn lose(cache: &Cache, kind: &str, data: &str) {
        let frame = format!(r#"{{"op":0,"s":9,"t":"{kind}","d":{data}}}"#);
        let rda_gateway::dispatch::Payload::ParseError(failed) =
            rda_gateway::pipeline::process::parse(frame.into())
        else {
            panic!("{kind} parsed");
        };
        rda_gateway::pipeline::process::mark_unparsed(cache, &failed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_event_that_does_not_parse_has_its_guild_fetched() {
        let (discord, cache) = setup();
        let (_clock, registry, _stop) = start(&discord, &cache);
        lose(
            &cache,
            "GUILD_ROLE_UPDATE",
            r#"{"guild_id":"197038439483310086","role":{"id":"5","name":7}}"#,
        );
        assert_eq!(state(&cache), GuildCacheState::Suspect);
        settle().await;
        assert_eq!(discord.calls().len(), 5);
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Partial);
        assert_eq!(counted(&registry, "fetched"), 1.0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_guild_create_that_does_not_parse_is_fetched_over_rest() {
        let (discord, _) = setup();
        let cache = Arc::new(Cache::new());
        let (clock, _registry, _stop) = start(&discord, &cache);
        apply(&cache, EventKind::Ready, READY);
        assert_eq!(state(&cache), GuildCacheState::Loading);
        clock.advance(Duration::from_secs(3)).await;
        settle().await;
        assert!(discord.calls().is_empty(), "loading guilds are not fetched");
        lose(
            &cache,
            "GUILD_CREATE",
            r#"{"id":"197038439483310086","name":["not","a","name"]}"#,
        );
        // The refresher looks for new marks once a second.
        clock.advance(INTERVAL).await;
        settle().await;
        assert_eq!(discord.calls().len(), 5);
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Partial);
        let cached = cache.guild(guild()).unwrap();
        assert_eq!(cached.structure().name(), "Discord Testers");
        assert!(cache.current_member(guild()).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_guild_create_of_a_new_guild_is_fetched_as_well() {
        let (discord, _) = setup();
        let cache = Arc::new(Cache::new());
        let ready = READY.replace(r#"{"id":"197038439483310086","unavailable":true}"#, "");
        apply(&cache, EventKind::Ready, &ready);
        let (_clock, _registry, _stop) = start(&discord, &cache);
        lose(
            &cache,
            "GUILD_CREATE",
            r#"{"id":"197038439483310086","roles":1}"#,
        );
        settle().await;
        assert_eq!(discord.calls().len(), 5);
        cache.run_commands(0);
        assert_eq!(state(&cache), GuildCacheState::Partial);
    }

    #[tokio::test(start_paused = true)]
    async fn guilds_loading_or_stale_after_ready_are_not_fetched() {
        let discord = MockDiscord::new();
        let cache = Arc::new(Cache::new());
        let (clock, _registry, _stop) = start(&discord, &cache);
        apply(&cache, EventKind::Ready, READY);
        assert_eq!(state(&cache), GuildCacheState::Loading);
        clock.advance(Duration::from_secs(3)).await;
        apply(&cache, EventKind::GuildCreate, GUILD);
        apply(&cache, EventKind::Ready, READY);
        assert_eq!(state(&cache), GuildCacheState::Stale);
        clock.advance(Duration::from_secs(3)).await;
        apply(&cache, EventKind::GuildCreate, GUILD);
        clock.advance(Duration::from_secs(3)).await;
        settle().await;
        assert_eq!(state(&cache), GuildCacheState::Ready);
        assert!(discord.calls().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_stops_the_refresher() {
        let (discord, cache) = setup();
        let (clock, _registry, stop) = start(&discord, &cache);
        settle().await;
        stop.cancel();
        settle().await;
        cache.mark_suspect(guild());
        clock.advance(Duration::from_secs(10)).await;
        settle().await;
        assert!(discord.calls().is_empty());
    }

    #[test]
    fn backoff_doubles_from_the_interval_up_to_the_cap() {
        assert_eq!(backoff(0), INTERVAL);
        assert_eq!(backoff(1), Duration::from_secs(2));
        assert_eq!(backoff(3), Duration::from_secs(8));
        assert_eq!(backoff(6), MAX_BACKOFF);
        assert_eq!(backoff(u32::MAX), MAX_BACKOFF);
    }
}
