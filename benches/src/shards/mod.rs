//! The large shard simulation: thousands of shards against a fake Discord
//! on a paused clock, through cold start, a reconnect storm, zombie
//! connections, invalid sessions and a Discord outage.
//!
//! Every shard runs RDA's real session state machine
//! ([`Session`](rda_gateway::shard::session::Session)), reconnect governor
//! and session start accounting, and waits for one shared
//! [`MemoryIdentifyQueue`] with `max_concurrency` buckets, the way the
//! shard IO task does; only the socket is replaced by frames passed in
//! memory with a fixed latency. Time is tokio's paused time behind a
//! [`TestClock`]: a simulated hour takes seconds, and the same seed gives
//! the same run.
//!
//! After the run, [`Report::violations`] lists every broken invariant:
//!
//! - **identify pacing:** no bucket identified twice within 5 seconds;
//! - **session starts:** Discord never counted more starts than its limit;
//! - **events:** every event of a session reached the bot exactly once
//!   and in order; events of a session Discord invalidated are counted as
//!   lost, never silently dropped;
//! - **recovery:** every scenario recovered within its bound;
//! - **memory:** what Discord holds per shard and the heap per shard stay
//!   bounded;
//! - **no shard stopped** for good (unless a test expects it).

mod shard;
mod world;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Mono, Wall};
use rda_gateway::shard::identify::SessionStarts;
use rda_gateway::shard::session::{Session, SessionConfig, ShardId};
use rda_model::gateway::{GatewayBotSessionStartLimit, Intents};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_store::identify::MemoryIdentifyQueue;
use tokio::sync::watch;
use tokio::task::LocalSet;

use crate::measure::{self, Heap, Stopwatch};
use world::World;

/// Shards in the default run: small enough for any machine and for CI.
pub const DEFAULT_SHARDS: u32 = 512;
/// Shards in the full run.
pub const FULL_SHARDS: u32 = 10_000;

/// A disruption the simulation plays once every shard is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scenario {
    /// Every shard starts from nothing; played first, always.
    ColdStart,
    /// Discord sends RECONNECT (opcode 7) to every shard at once.
    ReconnectStorm,
    /// The connections of `per_mille` of the shards go silent: Discord
    /// sends nothing and ignores heartbeats, until the shard notices.
    Zombies {
        /// The share of shards hit, in per mille.
        per_mille: u16,
    },
    /// Discord invalidates the sessions of `per_mille` of the shards
    /// (INVALID_SESSION, `d=false`), and answers the first new IDENTIFY of
    /// `rejected_per_mille` of those with INVALID_SESSION again.
    InvalidSessions {
        /// The share of shards hit, in per mille.
        per_mille: u16,
        /// The share of hit shards whose next IDENTIFY is refused.
        rejected_per_mille: u16,
    },
    /// Every connection drops and connecting fails for `duration`; after
    /// it, Discord has lost `lost_per_mille` of the sessions and refuses
    /// their RESUME.
    Outage {
        /// How long Discord is unreachable.
        duration: Duration,
        /// The share of sessions lost, in per mille.
        lost_per_mille: u16,
    },
}

impl Scenario {
    /// A short name for reports.
    pub fn name(&self) -> &'static str {
        match self {
            Self::ColdStart => "cold start",
            Self::ReconnectStorm => "reconnect storm",
            Self::Zombies { .. } => "zombie connections",
            Self::InvalidSessions { .. } => "invalid sessions",
            Self::Outage { .. } => "discord outage",
        }
    }
}

/// How to run the simulation.
#[derive(Clone, Debug)]
pub struct Config {
    /// The number of shards.
    pub shards: u32,
    /// Identify buckets (`max_concurrency` from `GET /gateway/bot`).
    pub max_concurrency: u16,
    /// Fixes every choice of the run.
    pub seed: u64,
    /// One-way latency of every frame.
    pub latency: Duration,
    /// The heartbeat interval HELLO announces.
    pub heartbeat_interval: Duration,
    /// How often Discord generates an event for each shard.
    pub event_interval: Duration,
    /// How long the shards run undisturbed before each scenario and at the
    /// end.
    pub settle: Duration,
    /// How many already delivered events Discord replays on every resume
    /// (the bot must discard them).
    pub replay_duplicates: u64,
    /// The scenarios after the cold start, in order.
    pub scenarios: Vec<Scenario>,
    /// Discord's daily session start limit; `None` takes
    /// `max(1000, 5 × shards)` (Discord gives large bots
    /// `max(2000, guilds / 1000 × 5)`; this assumes 1,000 guilds per shard).
    pub start_limit: Option<u32>,
}

impl Config {
    /// The standard run with `shards` shards: 16 identify buckets and
    /// every scenario.
    pub fn new(shards: u32) -> Self {
        Self {
            shards,
            max_concurrency: 16,
            seed: 0x5EED,
            latency: Duration::from_millis(40),
            // discord: discord-api-docs developers/events/gateway.mdx, the
            // example HELLO: 41,250 ms.
            heartbeat_interval: Duration::from_millis(41_250),
            event_interval: Duration::from_secs(20),
            settle: Duration::from_secs(60),
            replay_duplicates: 2,
            scenarios: vec![
                Scenario::ReconnectStorm,
                Scenario::Zombies { per_mille: 50 },
                Scenario::InvalidSessions {
                    per_mille: 50,
                    rejected_per_mille: 200,
                },
                Scenario::Outage {
                    duration: Duration::from_secs(180),
                    lost_per_mille: 300,
                },
            ],
            start_limit: None,
        }
    }

    fn start_limit(&self) -> u32 {
        self.start_limit
            .unwrap_or_else(|| self.shards.saturating_mul(5).max(1000))
    }
}

/// Counts kept over the whole run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    /// IDENTIFY payloads Discord received.
    pub identifies: u64,
    /// RESUME payloads Discord received.
    pub resumes: u64,
    /// Identifies of one bucket less than 5 seconds apart.
    pub pacing_violations: u64,
    /// Identifies Discord counted beyond its daily limit.
    pub start_limit_breaches: u64,
    /// Session starts the client's own count refused.
    pub refused_starts: u64,
    /// Events Discord generated.
    pub generated: u64,
    /// Events the bot processed.
    pub processed: u64,
    /// Events of sessions Discord invalidated before they were delivered.
    pub lost: u64,
    /// Events the bot processed twice.
    pub duplicates: u64,
    /// Events skipped without their session being invalidated.
    pub gaps: u64,
    /// Connections that went silent.
    pub zombies: u64,
    /// The most events Discord held for one shard's resume.
    pub max_buffer: usize,
}

/// The outcome of one scenario.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScenarioResult {
    /// What was played.
    pub scenario: Scenario,
    /// Shards it hit.
    pub hit: u32,
    /// Simulated time until every shard was connected again; `None` if it
    /// never recovered.
    pub recovery: Option<Duration>,
    /// The longest recovery that passes.
    pub bound: Duration,
    /// IDENTIFY payloads sent during the scenario.
    pub identifies: u64,
    /// RESUME payloads sent during the scenario.
    pub resumes: u64,
}

impl ScenarioResult {
    /// Whether the scenario recovered within its bound.
    pub fn passed(&self) -> bool {
        self.recovery.is_some_and(|recovery| recovery <= self.bound)
    }
}

/// What a run measured.
#[derive(Clone, Debug)]
pub struct Report {
    /// The configuration of the run.
    pub config: Config,
    /// Discord's daily session start limit in the run.
    pub start_limit: u32,
    /// Session starts Discord counted.
    pub discord_starts: u32,
    /// The cold start and every scenario, in order.
    pub scenarios: Vec<ScenarioResult>,
    /// Counts over the whole run.
    pub counters: Counters,
    /// Shards that stopped for good, with the reason.
    pub stopped: Vec<(u32, String)>,
    /// Simulated time of the whole run.
    pub simulated: Duration,
    /// Real time of the whole run.
    pub real: Duration,
    /// Heap retained by the connected shards after the cold start.
    pub heap_after_start: Heap,
    /// Heap use while playing the scenarios, relative to after the start.
    pub heap_scenarios: Heap,
}

impl Report {
    /// Heap bytes per connected shard after the cold start.
    pub fn heap_per_shard(&self) -> u64 {
        self.heap_after_start.retained() / u64::from(self.config.shards.max(1))
    }

    /// The most heap in use at one time during the run.
    pub fn heap_peak(&self) -> u64 {
        self.heap_after_start
            .peak
            .max(self.heap_after_start.retained() + self.heap_scenarios.peak)
    }

    /// The broken invariants; empty when the run passed.
    pub fn violations(&self) -> Vec<String> {
        let mut found = Vec::new();
        let counters = &self.counters;
        let mut check = |broken: bool, message: String| {
            if broken {
                found.push(message);
            }
        };
        check(
            counters.pacing_violations > 0,
            format!(
                "{} identifies broke the 5 s bucket pacing",
                counters.pacing_violations
            ),
        );
        check(
            counters.start_limit_breaches > 0,
            format!(
                "Discord counted {} session starts over its limit of {}",
                counters.start_limit_breaches, self.start_limit
            ),
        );
        check(
            counters.duplicates > 0,
            format!("{} events were processed twice", counters.duplicates),
        );
        check(
            counters.gaps > 0,
            format!("{} events were lost without accounting", counters.gaps),
        );
        let in_flight = counters
            .generated
            .saturating_sub(counters.processed + counters.lost);
        check(
            in_flight > u64::from(self.config.shards),
            format!("{in_flight} events were never delivered at the end"),
        );
        for result in &self.scenarios {
            check(
                !result.passed(),
                match result.recovery {
                    Some(recovery) => format!(
                        "{} took {:.1} s to recover (bound {:.1} s)",
                        result.scenario.name(),
                        recovery.as_secs_f64(),
                        result.bound.as_secs_f64()
                    ),
                    None => format!("{} never recovered", result.scenario.name()),
                },
            );
        }
        let buffer_bound = self.buffer_bound();
        check(
            counters.max_buffer > buffer_bound,
            format!(
                "Discord held {} events for one shard (bound {buffer_bound})",
                counters.max_buffer
            ),
        );
        check(
            self.heap_per_shard() > HEAP_PER_SHARD_BOUND,
            format!(
                "a shard used {} of heap (bound {})",
                measure::bytes(self.heap_per_shard()),
                measure::bytes(HEAP_PER_SHARD_BOUND)
            ),
        );
        for (shard, reason) in &self.stopped {
            check(true, format!("shard {shard} stopped: {reason}"));
        }
        found
    }

    /// The most events Discord may hold for one shard: what accumulates
    /// over the longest offline time plus two heartbeats, and the replayed
    /// duplicates.
    fn buffer_bound(&self) -> usize {
        let outage = self
            .config
            .scenarios
            .iter()
            .filter_map(|scenario| match scenario {
                Scenario::Outage { duration, .. } => Some(*duration),
                _ => None,
            })
            .max()
            .unwrap_or_default();
        let window = outage + self.config.heartbeat_interval * 3 + Duration::from_secs(60);
        let interval = self.config.event_interval.as_secs_f64().max(0.001);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let events = (window.as_secs_f64() / interval).ceil() as usize;
        events + usize::try_from(self.config.replay_duplicates).unwrap_or(0) + 4
    }

    /// The report as JSON, for CI artifacts.
    pub fn to_json(&self) -> serde_json::Value {
        let c = &self.counters;
        serde_json::json!({
            "benchmark": "shards",
            "shards": self.config.shards,
            "max_concurrency": self.config.max_concurrency,
            "seed": self.config.seed,
            "simulated_s": self.simulated.as_secs_f64(),
            "real_s": self.real.as_secs_f64(),
            "heap_per_shard_bytes": self.heap_per_shard(),
            "heap_peak_bytes": self.heap_peak(),
            "session_starts": self.discord_starts,
            "start_limit": self.start_limit,
            "scenarios": self.scenarios.iter().map(|r| serde_json::json!({
                "name": r.scenario.name(),
                "hit": r.hit,
                "recovery_s": r.recovery.map(|d| d.as_secs_f64()),
                "bound_s": r.bound.as_secs_f64(),
                "identifies": r.identifies,
                "resumes": r.resumes,
                "passed": r.passed(),
            })).collect::<Vec<_>>(),
            "events": {
                "generated": c.generated, "processed": c.processed, "lost": c.lost,
                "duplicates": c.duplicates, "gaps": c.gaps,
            },
            "identifies": c.identifies,
            "resumes": c.resumes,
            "pacing_violations": c.pacing_violations,
            "refused_starts": c.refused_starts,
            "max_buffer": c.max_buffer,
            "stopped": self.stopped.len(),
            "violations": self.violations(),
        })
    }
}

/// The heap one connected shard may use in the simulation: its session,
/// governor, task and Discord's side of it.
pub const HEAP_PER_SHARD_BOUND: u64 = 16 * 1024;

/// The state between the start and the scenarios.
struct Sim {
    world: Rc<RefCell<World>>,
    clock: TestClock,
    scenarios: watch::Sender<u64>,
    results: Vec<ScenarioResult>,
    heartbeat_interval: Duration,
}

/// Runs the simulation and returns what it measured. Builds its own
/// current-thread runtime with paused time.
///
/// # Panics
///
/// Panics when the runtime cannot be built.
pub fn run(config: &Config) -> Report {
    let stopwatch = Stopwatch::start();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("a current-thread runtime");
    let local = LocalSet::new();
    let (mut sim, heap_after_start) = measure::heap(|| local.block_on(&runtime, start(config)));
    let (end, heap_scenarios) =
        measure::heap(|| local.block_on(&runtime, play_all(&mut sim, config)));
    let world = sim.world.borrow();
    let report = Report {
        config: config.clone(),
        start_limit: world.start_limit,
        discord_starts: world.discord_starts,
        scenarios: sim.results.clone(),
        counters: world.counters.clone(),
        stopped: world.fatal.clone(),
        simulated: Duration::from_nanos(end.as_nanos()),
        real: Duration::ZERO,
        heap_after_start,
        heap_scenarios,
    };
    drop(world);
    // Ends the shard tasks (their scenario channel closes) inside the
    // runtime, which owns their timers.
    let _context = runtime.enter();
    drop(sim);
    drop(local);
    Report {
        real: stopwatch.elapsed(),
        ..report
    }
}

/// Spawns the shards and waits for the cold start to finish.
async fn start(config: &Config) -> Sim {
    let clock = TestClock::new(Wall::from_unix_millis(1_767_225_600_000));
    let shared_clock: Arc<dyn Clock> = Arc::new(clock.clone());
    let start_limit = config.start_limit();
    // discord: discord-api-docs developers/events/gateway.mdx, "Session
    // Start Limit Object": total, remaining, reset_after, max_concurrency.
    let limit: GatewayBotSessionStartLimit = serde_json::from_value(serde_json::json!({
        "total": start_limit,
        "remaining": start_limit,
        "reset_after": 86_400_000,
        "max_concurrency": config.max_concurrency,
    }))
    .expect("a valid session start limit");
    let starts = SessionStarts::new(&limit, shared_clock.mono(), config.shards);
    let world = Rc::new(RefCell::new(World::new(
        config.shards,
        config.seed,
        config.max_concurrency,
        starts,
        start_limit,
    )));
    let shared = shard::Shared {
        world: Rc::clone(&world),
        clock: Arc::clone(&shared_clock),
        queue: Arc::new(MemoryIdentifyQueue::new(
            Arc::clone(&shared_clock),
            config.max_concurrency,
        )),
        timing: shard::Timing {
            latency: config.latency,
            heartbeat_interval: config.heartbeat_interval,
            event_interval: config.event_interval,
            replay_duplicates: config.replay_duplicates,
        },
    };
    let (scenarios, receiver) = watch::channel(0);
    let token = Token::new("simulated.bot.token").expect("a token");
    world
        .borrow_mut()
        .begin(Scenario::ColdStart, 0, shared_clock.mono());
    for number in 0..config.shards {
        world.borrow_mut().hit(number, 1);
        let session = Session::new(SessionConfig::new(
            token.clone(),
            ShardId {
                number,
                total: config.shards,
            },
            Intents::GUILDS,
        ));
        drop(tokio::task::spawn_local(shard::run(
            number,
            session,
            shared.clone(),
            receiver.clone(),
        )));
    }
    let mut sim = Sim {
        world,
        clock,
        scenarios,
        results: Vec::new(),
        heartbeat_interval: config.heartbeat_interval,
    };
    let started = sim.clock.mono();
    let result = sim
        .await_recovery(Scenario::ColdStart, started, Duration::from_secs(10))
        .await;
    sim.results.push(result);
    sim
}

/// Plays every scenario after the cold start, then lets the shards settle.
/// Returns the simulated time at the end.
async fn play_all(sim: &mut Sim, config: &Config) -> Mono {
    for (index, &scenario) in config.scenarios.iter().enumerate() {
        if sim
            .results
            .last()
            .is_some_and(|last| last.recovery.is_none())
        {
            break;
        }
        sim.sleep(config.settle).await;
        let epoch = u64::try_from(index).unwrap_or(u64::MAX) + 1;
        let started = sim.clock.mono();
        sim.world.borrow_mut().begin(scenario, epoch, started);
        sim.scenarios.send_replace(epoch);
        let base = match scenario {
            Scenario::ColdStart | Scenario::ReconnectStorm => Duration::from_secs(10),
            // A silent connection is noticed at the second missed beat.
            Scenario::Zombies { .. } => sim.heartbeat_interval * 2 + Duration::from_secs(10),
            // INVALID_SESSION waits 1-5 s before identifying.
            Scenario::InvalidSessions { .. } => Duration::from_secs(20),
            // After the outage, the backoff is at most a minute.
            Scenario::Outage { duration, .. } => duration + Duration::from_secs(75),
        };
        let result = sim.await_recovery(scenario, started, base).await;
        sim.results.push(result);
    }
    sim.sleep(config.settle).await;
    sim.clock.mono()
}

impl Sim {
    async fn sleep(&self, duration: Duration) {
        self.clock
            .sleep_until(self.clock.mono().saturating_add(duration))
            .await;
    }

    /// Waits until every shard is connected again after `scenario`
    /// started at `started`, or gives up well past its bound.
    async fn await_recovery(
        &mut self,
        scenario: Scenario,
        started: Mono,
        base: Duration,
    ) -> ScenarioResult {
        let (identifies, resumes) = {
            let world = self.world.borrow();
            (world.counters.identifies, world.counters.resumes)
        };
        let mut bound = Duration::ZERO;
        let recovered = loop {
            let recovered_at = {
                let world = self.world.borrow();
                // Shards register as hit when they see the scenario, so
                // the bound can still grow.
                bound = bound.max(world.bound(base));
                world.recovered_at
            };
            if recovered_at.is_some() {
                break recovered_at;
            }
            let give_up = started.saturating_add(bound * 2 + Duration::from_secs(600));
            if self.clock.mono() >= give_up {
                break None;
            }
            self.sleep(Duration::from_millis(250)).await;
        };
        let world = self.world.borrow();
        ScenarioResult {
            scenario,
            hit: world.hits,
            recovery: recovered.map(|at| at.saturating_duration_since(started)),
            bound,
            identifies: world.counters.identifies - identifies,
            resumes: world.counters.resumes - resumes,
        }
    }
}

#[cfg(test)]
mod tests;
