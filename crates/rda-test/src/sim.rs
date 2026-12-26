//! [`Sim`]: a deterministic simulation harness: one seed fixes the clock,
//! the random numbers, the faults Discord injects and the recorded trace.
//!
//! A simulation bundles
//!
//! - a [`TestClock`] that only moves when the test (or tokio's paused-time
//!   auto-advance) moves it,
//! - a seeded [`SimRng`],
//! - a [`MockDiscord`] behind a fault-injecting transport: with the
//!   [`Faults`] you choose, requests are delayed, answered with `429` and a
//!   `retry_after`, with a `5xx`, or fail at the transport, all decided by
//!   the seed,
//! - (with the `gateway` feature) [`Sim::dispatch`], which sends a dispatch
//!   on a [`FakeGateway`](crate::gateway::FakeGateway) connection or drops
//!   the connection instead, decided by the seed,
//! - a [`Trace`] of every request, fault and gateway step in order.
//!
//! After a run, [`Sim::check_all`] (or [`Trace::check_all`]) checks the
//! oracles, properties every run must keep whatever the faults: each
//! interaction answered exactly once, no request after shutdown, injected
//! rate limits respected, per-key event order and no lost events. The last
//! two need the scenario's handlers to report events with
//! [`Sim::handled`] (and [`Sim::filtered`]); see the [`Trace`] checks for
//! each one's exact rule.
//!
//! [`Sim::run`] runs a scenario and returns its trace; if the scenario
//! panics, the panic message and standard error carry the seed, so the
//! failure reproduces with `Sim::new(seed)`. [`Sim::replay`] runs a
//! scenario again and checks that it matches a recorded trace.
//!
//! # Determinism
//!
//! The same seed and faults give the same trace when the scenario runs on
//! a current-thread tokio runtime with paused time
//! (`#[tokio::test(start_paused = true)]`, which is current-thread by
//! default) and gets its other inputs from the seed too. A multi-threaded
//! runtime makes the order of concurrent requests depend on the OS
//! scheduler.
//!
//! [`Sim::new`] also seeds the calling thread's `fastrand` generator, which
//! RDA uses for retry backoff and heartbeat jitter, so those waits repeat
//! as well. That generator is per thread; on a current-thread runtime every
//! task runs on the test's thread.
//!
//! # Examples
//!
//! ```
//! use rda_http::route::Method;
//! use rda_http::transport::Transport as _;
//! use rda_test::mock::MockResponse;
//! use rda_test::sim::{Faults, Sim, TraceKind};
//!
//! async fn scenario(sim: Sim) {
//!     sim.discord().respond_always(
//!         Method::Get,
//!         "/gateway",
//!         MockResponse::json(200, r#"{"url": "wss://gateway.discord.gg"}"#),
//!     );
//!     // Build the client with `.transport(sim.transport())` and
//!     // `sim.clock()`, then exercise the bot. Here: the transport directly.
//!     for _ in 0..20 {
//!         let request = http::Request::get("https://discord.com/api/v10/gateway")
//!             .body(bytes::Bytes::new())
//!             .unwrap();
//!         let _ = sim.transport().send(request).await;
//!     }
//! }
//!
//! # #[tokio::main(flavor = "current_thread", start_paused = true)]
//! # async fn main() {
//! let first = Sim::new(42).with_faults(Faults::chaos()).run(scenario).await;
//! let second = Sim::new(42).with_faults(Faults::chaos()).run(scenario).await;
//! assert_eq!(first, second);
//! assert_eq!(first.of_kind(TraceKind::Request).count(), 20);
//! # }
//! ```

mod oracle;
mod rng;
mod trace;

use std::fmt;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock as _, Wall};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use rda_rt::test::TestClock;

use crate::mock::{MockDiscord, MockResponse};

pub use oracle::{OracleFailure, OracleFailures};
pub use rng::SimRng;
pub use trace::{ParseTraceError, Trace, TraceDifference, TraceEntry, TraceKind};

/// The wall time a simulation starts at: 2026-01-01T00:00:00Z.
const START_WALL_MILLIS: i64 = 1_767_225_600_000;

/// How many of the last trace entries a failure report shows.
const REPORT_TAIL: usize = 10;

/// The faults a [`Sim`] injects, with their probabilities.
///
/// Probabilities are in per mille (`1000` = always). For each request one
/// number from `0..1000` is drawn and compared, in this order, with the
/// rate-limit, server-error and transport-error probabilities; their total
/// is effectively capped at `1000`. A request that draws a fault never
/// reaches the [`MockDiscord`]: it does not use up a queued response and
/// is not in [`MockDiscord::calls`], only in the trace.
///
/// [`Faults::default`] (the same as [`Faults::none`]) injects nothing;
/// [`Faults::chaos`] is a mix of everything for soak tests.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_test::sim::Faults;
///
/// let faults = Faults::none()
///     .latency(Duration::from_millis(20), Duration::from_millis(80))
///     .rate_limits(100)
///     .retry_after(Duration::from_millis(500), Duration::from_secs(2));
/// # let _ = faults;
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Faults {
    latency: (Duration, Duration),
    rate_limits: u16,
    retry_after: (Duration, Duration),
    server_errors: u16,
    transport_errors: u16,
    gateway_drops: u16,
}

impl Faults {
    /// No faults and no latency: every request is answered by the
    /// [`MockDiscord`] at once.
    pub fn none() -> Self {
        Self::default()
    }

    /// A bit of everything: 5 to 150 ms of latency, 3% rate limits
    /// (retry after 0.1 to 2 s), 2% server errors, 1% transport errors and
    /// 2% dropped gateway connections.
    pub fn chaos() -> Self {
        Self::none()
            .latency(Duration::from_millis(5), Duration::from_millis(150))
            .rate_limits(30)
            .retry_after(Duration::from_millis(100), Duration::from_secs(2))
            .server_errors(20)
            .transport_errors(10)
            .gateway_drops(20)
    }

    /// Delays every answer (and every injected fault) by a duration from
    /// `min` to `max`, drawn per request in whole milliseconds.
    #[must_use]
    pub fn latency(mut self, min: Duration, max: Duration) -> Self {
        self.latency = (min, max);
        self
    }

    /// Answers `per_mille` of the requests with a `429` of a per-route
    /// bucket, as Discord sends it: a `retry_after` from the
    /// [`retry_after`](Self::retry_after) range in the body and the
    /// `x-ratelimit-*` headers of an exhausted bucket (a bucket ID derived
    /// from the method and path, `remaining` `0`, `reset-after` equal to
    /// `retry_after`).
    #[must_use]
    pub fn rate_limits(mut self, per_mille: u16) -> Self {
        self.rate_limits = per_mille.min(1000);
        self
    }

    /// The range injected `429`s draw their `retry_after` from (whole
    /// milliseconds; default `0`, which Discord's header rounds up to one
    /// second).
    #[must_use]
    pub fn retry_after(mut self, min: Duration, max: Duration) -> Self {
        self.retry_after = (min, max);
        self
    }

    /// Answers `per_mille` of the requests with `500`, `502`, `503` or
    /// `504` (picked by the seed) and a Discord error body.
    #[must_use]
    pub fn server_errors(mut self, per_mille: u16) -> Self {
        self.server_errors = per_mille.min(1000);
        self
    }

    /// Fails `per_mille` of the requests at the transport with
    /// [`TransportErrorKind::Connect`] or [`TransportErrorKind::Timeout`],
    /// as if the connection failed.
    #[must_use]
    pub fn transport_errors(mut self, per_mille: u16) -> Self {
        self.transport_errors = per_mille.min(1000);
        self
    }

    /// Drops the gateway connection instead of sending `per_mille` of the
    /// dispatches sent with [`Sim::dispatch`].
    #[must_use]
    pub fn gateway_drops(mut self, per_mille: u16) -> Self {
        self.gateway_drops = per_mille.min(1000);
        self
    }
}

/// A deterministic simulation: clock, random numbers, a faulty
/// [`MockDiscord`] and a trace, all fixed by one seed.
///
/// See the [module documentation](self) for what it bundles and how to
/// keep runs deterministic. Cloning gives another handle to the same
/// simulation.
///
/// If a thread panics while it holds the last handle (and the panic did
/// not already go through [`run`](Self::run)), the seed is written to
/// standard error, so a failing test can always be reproduced.
/// [`failure_report`](Self::failure_report) also has the last trace entries.
#[derive(Clone)]
pub struct Sim(Arc<Inner>);

struct Inner {
    seed: u64,
    clock: TestClock,
    discord: MockDiscord,
    state: Mutex<State>,
    /// Set once the seed was reported, so it is reported only once.
    reported: AtomicBool,
}

struct State {
    rng: SimRng,
    faults: Faults,
    trace: Trace,
}

/// What the simulated network does with one request.
enum Fault {
    RateLimited(Duration),
    ServerError(u16),
    Transport(TransportErrorKind),
}

impl Sim {
    /// A simulation with `seed` and no faults, whose clock starts at
    /// 2026-01-01T00:00:00Z.
    ///
    /// It also seeds the calling thread's `fastrand` generator with `seed`
    /// (see the [module documentation](self)). Call it inside the tokio
    /// runtime the test uses, with paused time.
    pub fn new(seed: u64) -> Self {
        fastrand::seed(seed);
        Self(Arc::new(Inner {
            seed,
            clock: TestClock::new(Wall::from_unix_millis(START_WALL_MILLIS)),
            discord: MockDiscord::new(),
            state: Mutex::new(State {
                rng: SimRng::new(seed),
                faults: Faults::none(),
                trace: Trace::new(seed),
            }),
            reported: AtomicBool::new(false),
        }))
    }

    /// Sets the faults to inject from now on.
    #[must_use]
    pub fn with_faults(self, faults: Faults) -> Self {
        self.set_faults(faults);
        self
    }

    /// Changes the faults to inject from now on, for example to let Discord
    /// recover halfway through a scenario.
    pub fn set_faults(&self, faults: Faults) {
        self.state().faults = faults;
    }

    /// The seed the simulation runs with.
    pub fn seed(&self) -> u64 {
        self.0.seed
    }

    /// The simulation's clock. Give it to the client and the bot, and move
    /// time with [`TestClock::advance`].
    pub fn clock(&self) -> &TestClock {
        &self.0.clock
    }

    /// The mock behind the transport: queue its responses with
    /// [`MockDiscord::respond`] and friends.
    pub fn discord(&self) -> &MockDiscord {
        &self.0.discord
    }

    /// The transport to give to `Http::builder(..).transport(..)`: the
    /// [`MockDiscord`] with this simulation's faults and latency in front,
    /// recording every request in the trace.
    pub fn transport(&self) -> Arc<dyn Transport> {
        Arc::new(SimTransport(self.clone()))
    }

    /// The next 64 random bits of the simulation's generator.
    pub fn random(&self) -> u64 {
        self.state().rng.next_u64()
    }

    /// A random number in `0..bound` from the simulation's generator.
    ///
    /// # Panics
    ///
    /// When `bound` is `0`.
    pub fn random_below(&self, bound: u64) -> u64 {
        self.state().rng.below(bound)
    }

    /// `true` with a probability of `per_mille / 1000`, from the
    /// simulation's generator.
    pub fn chance(&self, per_mille: u16) -> bool {
        self.state().rng.chance(per_mille)
    }

    /// Adds a line of the test's own to the trace, such as an event the
    /// bot handled.
    pub fn note(&self, text: impl Into<String>) {
        self.record(TraceKind::Note, text.into());
    }

    /// A copy of the trace so far.
    pub fn trace(&self) -> Trace {
        self.state().trace.clone()
    }

    /// Records that the dispatch with sequence number `seq` reached a
    /// handler, for the event key `key` (a channel ID, a guild and user
    /// pair, or whatever orders the events in the bot under test). Call
    /// it at the start of each handler; [`check_all`](Self::check_all)
    /// then checks that no dispatch was lost and that each key's events
    /// arrived in order. A scenario that sends events with
    /// [`dispatch`](Self::dispatch) must report every one of them (with
    /// this or [`filtered`](Self::filtered)), or the lost-events oracle
    /// fails; see [`Trace::check_no_lost_events`].
    ///
    /// Only the sequence number is reported, not the connection: each
    /// report is matched with the earliest unreported dispatch of that
    /// number, which gives it the dispatch's
    /// [epoch](crate::gateway::Connection::epoch).
    ///
    /// `key` must not contain spaces.
    pub fn handled(&self, seq: u64, key: impl fmt::Display) {
        self.record(TraceKind::Handled, format!("seq {seq} key {key}"));
    }

    /// Records that the dispatch with sequence number `seq` was dropped on
    /// purpose (filtered out by the bot), so the lost-events oracle does
    /// not count it as lost.
    pub fn filtered(&self, seq: u64) {
        self.record(TraceKind::Handled, format!("seq {seq} filtered"));
    }

    /// Tells the lost-events oracle that the scenario's handlers report
    /// interactions too, so an `INTERACTION_CREATE` sent with
    /// [`dispatch`](Self::dispatch) and never reported counts as lost.
    ///
    /// Without it interactions need no report: the interactions oracle
    /// already fails when one is not answered. Call it once, anywhere in
    /// the scenario; it applies to the whole trace.
    pub fn expect_interaction_reports(&self) {
        self.record(TraceKind::Handled, oracle::INTERACTIONS_REPORTED.to_owned());
    }

    /// Records that the bot finished shutting down: from here on no REST
    /// request may be sent.
    pub fn shutdown_complete(&self) {
        self.record(TraceKind::Shutdown, "complete".to_owned());
    }

    /// Checks the oracles on the trace so far; see [`Trace::check_all`].
    ///
    /// # Errors
    ///
    /// Every broken oracle, with the seed to reproduce the run.
    pub fn check_all(&self) -> Result<(), OracleFailures> {
        self.trace().check_all()
    }

    /// Sends the dispatch `event` with JSON `data` on `connection`, or, with
    /// the [`gateway_drops`](Faults::gateway_drops) probability, closes the
    /// connection with code `4000` instead, as if it dropped. Both are
    /// recorded in the trace.
    ///
    /// Returns the dispatch's sequence number, or `None` when the connection
    /// was dropped; accept the shard's reconnect on the
    /// [`FakeGateway`](crate::gateway::FakeGateway) then.
    ///
    /// The trace entry, `dispatch <event> seq <n> epoch <e>`, carries the
    /// connection's [epoch](crate::gateway::Connection::epoch), as sequence
    /// numbers start again on every new session. It is recorded before the
    /// frame is sent, so a handler's report always comes after it.
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    #[cfg(feature = "gateway")]
    pub async fn dispatch(
        &self,
        connection: &mut crate::gateway::Connection,
        event: &str,
        data: &str,
    ) -> std::io::Result<Option<u64>> {
        let dropped = {
            let mut state = self.state();
            let per_mille = state.faults.gateway_drops;
            state.rng.chance(per_mille)
        };
        if dropped {
            // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx
            // (close code 4000 "Unknown error", reconnect allowed).
            self.record(
                TraceKind::Gateway,
                format!("drop instead of {event} (close 4000)"),
            );
            connection.close(4000, "simulated connection drop").await?;
            return Ok(None);
        }
        let seq = connection.seq() + 1;
        let epoch = connection.epoch();
        // An interaction's ID lets the oracle check that it was answered.
        let interaction = (event == "INTERACTION_CREATE")
            .then(|| serde_json::from_str::<serde_json::Value>(data).ok())
            .flatten()
            .and_then(|data| data.get("id")?.as_str().map(str::to_owned));
        let mut text = format!("dispatch {event} seq {seq} epoch {epoch}");
        if let Some(id) = interaction {
            text.push_str(&format!(" interaction {id}"));
        }
        // Recorded first: the bot may handle the event while the send is
        // still being flushed.
        self.record(TraceKind::Gateway, text);
        let sent = connection.dispatch(event, data).await?;
        debug_assert_eq!(sent, seq, "the connection numbers dispatches by one");
        Ok(Some(sent))
    }

    /// Runs `scenario` with this simulation and returns the trace.
    ///
    /// # Panics
    ///
    /// When the scenario panics: the panic is raised again with the seed
    /// and the last trace entries added to its message (also written to
    /// standard error), so the failure reproduces with `Sim::new(seed)`.
    pub async fn run<F>(self, scenario: F) -> Trace
    where
        F: AsyncFnOnce(Sim),
    {
        let mut future = std::pin::pin!(scenario(self.clone()));
        let outcome = std::future::poll_fn(|cx| {
            match std::panic::catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
                Ok(Poll::Pending) => Poll::Pending,
                Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
                Err(payload) => Poll::Ready(Err(payload)),
            }
        })
        .await;
        if let Err(payload) = outcome {
            let message = payload
                .downcast_ref::<&str>()
                .map(|message| (*message).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "the scenario panicked".to_owned());
            let report = self.failure_report();
            self.0.reported.store(true, Ordering::SeqCst);
            report_to_stderr(&report);
            std::panic::panic_any(format!("{message}\n{report}"));
        }
        self.trace()
    }

    /// Runs `scenario` like [`run`](Self::run) and checks that its trace
    /// matches `expected`, a trace recorded earlier (for example loaded with
    /// [`Trace::parse`]). Returns the new trace.
    ///
    /// Build the simulation with the recorded seed
    /// (`Sim::new(expected.seed())`) and the same faults as the recording.
    ///
    /// # Panics
    ///
    /// When this simulation's seed is not the recorded one, when the
    /// scenario panics, or when the traces differ: the message names the
    /// first differing entry and the seed.
    pub async fn replay<F>(self, expected: &Trace, scenario: F) -> Trace
    where
        F: AsyncFnOnce(Sim),
    {
        assert_eq!(
            self.seed(),
            expected.seed(),
            "replay needs the recorded seed: build it with Sim::new({})",
            expected.seed()
        );
        let seed = self.seed();
        let actual = self.run(scenario).await;
        if let Some(difference) = actual.first_difference(expected) {
            panic!("replay of seed {seed} does not match the recording: {difference}");
        }
        actual
    }

    /// The text written when a simulation fails: the seed, how to rerun
    /// it and the last trace entries.
    pub fn failure_report(&self) -> String {
        let seed = self.seed();
        let state = self.state();
        let entries = state.trace.entries();
        let mut report = format!(
            "simulation failed with seed {seed}; reproduce it with `Sim::new({seed})` \
             ({} trace entries",
            entries.len()
        );
        if entries.is_empty() {
            report.push(')');
        } else {
            report.push_str(", the last ones:)");
            for entry in &entries[entries.len().saturating_sub(REPORT_TAIL)..] {
                report.push_str("\n  ");
                report.push_str(&entry.to_string());
            }
        }
        report
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A panicking scenario must not hide the trace from the report.
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record(&self, kind: TraceKind, text: String) {
        let at = Duration::from_nanos(self.0.clock.mono().as_nanos());
        self.state().trace.push(TraceEntry::new(at, kind, text));
    }

    /// Draws the fault and latency for one request. Always draws the same
    /// number of values per outcome, so changing a probability changes
    /// which requests fail, not the shape of the rest of the sequence.
    fn decide(&self) -> (Option<Fault>, Duration) {
        let mut state = self.state();
        let State { rng, faults, .. } = &mut *state;
        let roll = rng.below(1000);
        let rate_limits = u64::from(faults.rate_limits);
        let server_errors = rate_limits + u64::from(faults.server_errors);
        let transport_errors = server_errors + u64::from(faults.transport_errors);
        let fault = if roll < rate_limits {
            let (min, max) = faults.retry_after;
            Some(Fault::RateLimited(rng.duration_between(min, max)))
        } else if roll < server_errors {
            const STATUSES: [u16; 4] = [500, 502, 503, 504];
            let index = usize::try_from(rng.below(4)).unwrap_or(0);
            Some(Fault::ServerError(STATUSES[index]))
        } else if roll < transport_errors {
            Some(Fault::Transport(if rng.chance(500) {
                TransportErrorKind::Connect
            } else {
                TransportErrorKind::Timeout
            }))
        } else {
            None
        };
        let (min, max) = faults.latency;
        (fault, rng.duration_between(min, max))
    }
}

impl fmt::Debug for Sim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sim")
            .field("seed", &self.0.seed)
            .field("trace", &self.state().trace.len())
            .finish_non_exhaustive()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.reported.load(Ordering::SeqCst) {
            let seed = self.seed;
            report_to_stderr(&format!(
                "simulation failed with seed {seed}; reproduce it with `Sim::new({seed})`"
            ));
        }
    }
}

/// Writes a failure report to standard error, where test harnesses and CI
/// logs show it even when the panic message is lost.
#[expect(clippy::print_stderr, reason = "the seed must reach the test output")]
fn report_to_stderr(report: &str) {
    eprintln!("{report}");
}

/// An injected `429` for an exhausted per-route bucket.
// discord: discord-api-docs developers/topics/rate-limits.mdx (Header Format;
// 429 responses carry the bucket headers and a JSON body with `retry_after`).
fn rate_limited(request: &http::Request<Bytes>, retry_after: Duration) -> MockResponse {
    // FNV-1a over method and path: a stable, opaque bucket ID per route.
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in request
        .method()
        .as_str()
        .bytes()
        .chain(request.uri().path().bytes())
    {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
    }
    MockResponse::rate_limited(retry_after, false)
        .header("x-ratelimit-bucket", format!("{hash:016x}"))
        .header("x-ratelimit-limit", "5")
        .header("x-ratelimit-remaining", "0")
        .header(
            "x-ratelimit-reset-after",
            format!("{:.3}", retry_after.as_secs_f64()),
        )
}

/// The transport [`Sim::transport`] returns.
struct SimTransport(Sim);

impl Transport for SimTransport {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let sim = &self.0;
        let (fault, mut latency) = sim.decide();
        let (result, outcome) = match fault {
            Some(Fault::RateLimited(retry_after)) => (
                rate_limited(&request, retry_after).build(),
                format!("429 injected, retry after {}ms", retry_after.as_millis()),
            ),
            Some(Fault::ServerError(status)) => (
                MockResponse::error(status, 0, "simulated server error").build(),
                format!("{status} injected"),
            ),
            Some(Fault::Transport(kind)) => (
                Err(TransportError::new(kind, None)),
                format!("transport error {kind:?} injected"),
            ),
            None => {
                let (delay, result) = sim.discord().answer(&request);
                latency += delay;
                let outcome = match &result {
                    Ok(response) => response.status().as_u16().to_string(),
                    Err(error) => format!("transport error {:?}", error.kind()),
                };
                (result, outcome)
            }
        };
        let path = request
            .uri()
            .path_and_query()
            .map_or_else(String::new, ToString::to_string);
        sim.record(
            TraceKind::Request,
            format!(
                "{} {path} -> {outcome} after {}ms",
                request.method(),
                latency.as_millis()
            ),
        );
        let clock = sim.0.clock.clone();
        Box::pin(async move {
            if !latency.is_zero() {
                clock.sleep(latency).await;
            }
            result
        })
    }
}
