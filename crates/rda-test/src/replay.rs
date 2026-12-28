//! Replaying a recording against a bot under test (feature `replay`).
//!
//! A [recording](rda::record) of a production bot holds the gateway
//! dispatches it received and the REST exchanges it made. [`Replay`]
//! feeds those dispatches, in order and at their recorded times, to a
//! [`Client`](rda::client::Client) built by the test, answers its REST calls with the recorded
//! responses, and reports the calls it made in a [`ReplayReport`], which
//! compares them with the recorded ones. Time is a [`TestClock`] that
//! starts at the recording's wall time and is moved to each entry's
//! offset, so timers, cooldowns and timestamps behave as they did in
//! production, and two runs of the same recording do the same thing.
//!
//! ```no_run
//! use rda::client::Client;
//! use rda::record::Recording;
//! use rda_test::replay::Replay;
//! # fn token() -> rda::model::secret::Token { unimplemented!() }
//!
//! #[tokio::test(flavor = "current_thread", start_paused = true)]
//! async fn the_incident_of_monday_no_longer_double_posts() {
//!     let recording = Recording::read("tests/recordings/incident.jsonl").unwrap();
//!     let report = Replay::new(recording)
//!         .run(Client::builder(token()) /* .commands(..) as in the bot */)
//!         .await;
//!     report.assert_same_rest();
//! }
//! ```
//!
//! # How it runs
//!
//! - The client runs as a worker fed by the replay instead of shards, so
//!   nothing connects anywhere; `GET /gateway/bot` is neither needed nor
//!   compared.
//! - The test must run on a current-thread tokio runtime with paused
//!   time (`#[tokio::test(start_paused = true)]`), which the
//!   [`TestClock`] needs.
//! - After each dispatch the replay lets the bot run until the event is
//!   done and no new REST call came for a while, without moving time.
//!   Then time moves to the next entry; timers due in between fire in
//!   order. After the last entry, time moves on by
//!   [`tail`](Replay::tail) so retries and delayed work finish.
//! - REST calls are answered with the recorded response of the same
//!   method and route, in recorded order. Rate limit headers are left
//!   out (only `retry-after` and the 429 scope stay), so the replay does
//!   not wait for recorded buckets. A call the recording has no answer
//!   for gets a `404` and shows up as unexpected in the report.
//! - Reconnects and invalidated sessions replay as sessions: each `READY`
//!   after the first on a shard starts a new session epoch, as a live
//!   shard does after an Invalid Session that could not be resumed, so
//!   events after it order after the old session's even though their
//!   sequence numbers start over. Reconnect and Invalid Session frames
//!   (recordings of format version 2) are not delivered to the bot; they
//!   are listed in [`ReplayReport::signals`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rda::client::ClientBuilder;
use rda::record::{Body, GatewayEntry, Recording, Redactor, RestEntry};
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::pipeline::watermark::SeqToken;
use rda_gateway::source::{Deliveries, Delivery, EventEnvelope, EventSource, SourceError};
use rda_http::client::Http;
use rda_http::route::{Method, Route};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use rda_model::secret::Token;
use rda_model::timestamp::Timestamp;
use rda_rt::test::TestClock;
use rda_rt::tokio::{Cancellation, TaskTracker, TokioRuntime};
use serde_json::Value;

/// Routes the replay does not compare: a worker runs no shards.
const GATEWAY_ROUTES: [&str; 2] = ["/gateway", "/gateway/bot"];
/// How many scheduler turns without a new REST call count as settled.
const QUIET_TURNS: usize = 64;
/// The most scheduler turns spent on one entry before time moves on.
const MAX_TURNS: usize = 20_000;

/// Replays a [`Recording`] against a bot under test; see the
/// [module](self) documentation.
#[derive(Debug)]
pub struct Replay {
    recording: Recording,
    tail: Duration,
    clock: TestClock,
}

impl Replay {
    /// A replay of `recording`. Call it on the test's runtime, with time
    /// paused.
    pub fn new(recording: Recording) -> Self {
        Self {
            clock: TestClock::new(recording.started_at.to_wall()),
            recording,
            tail: Duration::from_secs(10),
        }
    }

    /// The replay's clock: it starts at the recording's wall time and is
    /// moved to each entry's time. The client under replay uses it; give
    /// it to code of the test that needs the same time.
    pub fn clock(&self) -> &TestClock {
        &self.clock
    }

    /// How far time moves on after the last entry, so delayed work and
    /// retries finish. Default 10 s.
    #[must_use]
    pub fn tail(mut self, tail: Duration) -> Self {
        self.tail = tail;
        self
    }

    /// Builds the client from `builder` (with the replay's clock and event
    /// source), replays every gateway entry, stops the client and reports
    /// the REST calls it made.
    ///
    /// # Panics
    ///
    /// When `builder` does not build, outside a current-thread tokio
    /// runtime with paused time, or when the client stops on its own
    /// before the replay ends (the panic says why).
    pub async fn run(self, builder: ClientBuilder) -> ReplayReport {
        let clock = self.clock;
        let clock_arc: Arc<dyn Clock> = Arc::new(clock.clone());
        let recorded: Vec<RestEntry> = self.recording.rest().cloned().collect();
        let keep_content = self.recording.keep_content;
        let transport = Arc::new(ReplayTransport::new(&recorded, keep_content));
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(tracker.clone());
        // The token only signs the requests the replay answers itself.
        let (http, _limiter) = Http::builder(Token::new("replay.token").expect("a valid token"))
            .transport(Arc::clone(&transport) as Arc<dyn Transport>)
            .build(&runtime, Arc::clone(&clock_arc))
            .expect("the replay's REST client builds");
        let (source, deliveries) = ReplaySource::new();
        let client = builder
            .clock(Arc::clone(&clock_arc))
            .source(rda::broker::Broker::custom(source))
            .build()
            .unwrap_or_else(|error| panic!("the client under replay does not build: {error}"));
        let stop = Cancellation::new();
        let mut running = tokio::spawn({
            let (client, stop) = (client.clone(), stop.clone());
            async move { rda::__private::serve_client(&client, http, tracker, stop.cancelled()).await }
        });
        let deliveries = take(&deliveries, &mut running).await;

        let mut now = Duration::ZERO;
        let mut sessions = ShardSessions::default();
        let mut signals = Vec::new();
        for (index, entry) in self.recording.gateway().enumerate() {
            if running.is_finished() {
                break;
            }
            if entry.at > now {
                clock.advance(entry.at - now).await;
                now = entry.at;
            }
            if entry.signal().is_some() {
                signals.push(entry.clone());
                continue;
            }
            let Some(event) = entry.event() else { continue };
            let epoch = sessions.epoch(entry.shard, event == "READY");
            let seq = entry.seq().unwrap_or(index as u64 + 1);
            let raw = Bytes::from(entry.frame.to_string());
            let envelope = EventEnvelope::new(
                entry.shard,
                "replay",
                epoch,
                seq,
                0,
                event,
                raw,
                clock.wall(),
            );
            let done = Arc::new(AtomicBool::new(false));
            let token = SeqToken::external(epoch, seq, {
                let done = Arc::clone(&done);
                move || done.store(true, Ordering::Release)
            });
            if deliveries
                .send(Delivery::new(envelope, token))
                .await
                .is_err()
            {
                break;
            }
            settle(&transport, || done.load(Ordering::Acquire)).await;
        }
        let step = Duration::from_secs(1);
        let mut left = self.tail;
        while !left.is_zero() && !running.is_finished() {
            let by = left.min(step);
            clock.advance(by).await;
            left -= by;
            settle(&transport, || true).await;
        }
        let stopped_early = running.is_finished();
        stop.cancel();
        let result = running.await.expect("the client task does not panic");
        if stopped_early {
            panic!(
                "the client stopped before the replay ended: {}",
                why(result)
            );
        }
        ReplayReport {
            recorded,
            calls: transport.calls(),
            started_at: self.recording.started_at,
            keep_content,
            signals,
            sessions: sessions.epochs,
        }
    }
}

/// The session epoch of each shard during a replay.
#[derive(Default)]
struct ShardSessions {
    /// The current epoch of each shard that delivered an event.
    epochs: BTreeMap<u32, u64>,
}

impl ShardSessions {
    /// The epoch of the next event of `shard`: a `READY` (`ready`) after
    /// the shard's first event starts a new session, as a live shard's
    /// epoch counts up with every `READY`.
    fn epoch(&mut self, shard: u32, ready: bool) -> u64 {
        let epoch = self.epochs.entry(shard).or_insert(0);
        if *epoch == 0 || ready {
            *epoch += 1;
        }
        *epoch
    }
}

/// Why a client stopped that nobody had told to.
fn why(result: rda::Result) -> String {
    result
        .err()
        .map_or_else(|| "no error".to_owned(), |error| error.to_string())
}

/// Waits (in scheduler turns, without moving time) for the source to hand
/// over its deliveries.
async fn take(
    slot: &Arc<Mutex<Option<Deliveries>>>,
    running: &mut tokio::task::JoinHandle<rda::Result>,
) -> Deliveries {
    for _ in 0..MAX_TURNS * 10 {
        if let Some(deliveries) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
            return deliveries;
        }
        if running.is_finished() {
            let result = running.await.expect("the client task does not panic");
            panic!(
                "the client stopped while starting: {}; did the recording answer its startup calls?",
                why(result)
            );
        }
        tokio::task::yield_now().await;
    }
    panic!("the client under replay did not start");
}

/// Lets the bot run until `done` holds and no REST call came for a while,
/// or the turn budget is spent (a handler waits for time).
async fn settle(transport: &ReplayTransport, done: impl Fn() -> bool) {
    let mut quiet = 0;
    let mut calls = transport.count();
    for _ in 0..MAX_TURNS {
        tokio::task::yield_now().await;
        let now = transport.count();
        if now == calls && done() {
            quiet += 1;
            if quiet >= QUIET_TURNS {
                return;
            }
        } else {
            quiet = 0;
            calls = now;
        }
    }
}

/// The client's event source: hands its deliveries to the replay.
#[derive(Clone)]
struct ReplaySource {
    slot: Arc<Mutex<Option<Deliveries>>>,
}

impl ReplaySource {
    fn new() -> (Self, Arc<Mutex<Option<Deliveries>>>) {
        let slot = Arc::new(Mutex::new(None));
        (
            Self {
                slot: Arc::clone(&slot),
            },
            slot,
        )
    }
}

impl EventSource for ReplaySource {
    fn run(
        self: Box<Self>,
        deliveries: Deliveries,
        cancel: Cancellation,
    ) -> BoxFuture<'static, Result<(), SourceError>> {
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(deliveries);
        Box::pin(async move {
            cancel.cancelled().await;
            Ok(())
        })
    }
}

/// A REST call the bot made during a replay.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ReplayedCall {
    /// The method.
    pub method: Method,
    /// The route template; `None` when the path matched no route.
    pub route: Option<&'static str>,
    /// The path that was called, without `/api/v10` and the query string.
    /// It has the IDs and tokens that the route template leaves out, as the
    /// recording gave them to the bot.
    pub path: String,
    /// The query string, if any.
    pub query: Option<String>,
    /// The request body, with the recording-independent redaction rules
    /// of the recording applied (see [`Redactor::stable`]) so it compares
    /// with a recorded one: with a recording that did not keep content,
    /// texts are placeholders.
    pub body: Body,
    /// The raw request body.
    pub raw_body: Bytes,
}

/// Answers requests with the recorded responses.
struct ReplayTransport {
    state: Mutex<TransportState>,
}

struct TransportState {
    answers: HashMap<(Method, String), VecDeque<RestEntry>>,
    calls: Vec<ReplayedCall>,
    /// Whether the recording kept content, so bodies compare by text.
    keep_content: bool,
}

impl ReplayTransport {
    fn new(recorded: &[RestEntry], keep_content: bool) -> Self {
        let mut answers: HashMap<(Method, String), VecDeque<RestEntry>> = HashMap::new();
        for entry in recorded {
            if let Some(route) = &entry.route {
                answers
                    .entry((entry.method, route.clone()))
                    .or_default()
                    .push_back(entry.clone());
            }
        }
        Self {
            state: Mutex::new(TransportState {
                answers,
                calls: Vec::new(),
                keep_content,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TransportState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self) -> usize {
        self.lock().calls.len()
    }

    fn calls(&self) -> Vec<ReplayedCall> {
        self.lock().calls.clone()
    }

    fn answer(
        &self,
        request: &http::Request<Bytes>,
    ) -> Result<http::Response<Bytes>, TransportError> {
        let method = parse_method(request.method());
        let path = request.uri().path();
        let path = path
            .strip_prefix("/api/v10")
            .or_else(|| path.strip_prefix("/api"))
            .unwrap_or(path);
        let route = method
            .and_then(|method| Route::recognize(method, path))
            .map(|route| route.template());
        let method = method.unwrap_or(Method::Get);
        let mut state = self.lock();
        let keep_content = state.keep_content;
        state.calls.push(ReplayedCall {
            method,
            route,
            path: path.to_owned(),
            query: request.uri().query().map(str::to_owned),
            body: stable_body(request.body(), keep_content),
            raw_body: request.body().clone(),
        });
        let answer = route.and_then(|route| {
            state
                .answers
                .get_mut(&(method, route.to_owned()))?
                .pop_front()
        });
        drop(state);
        match answer {
            Some(entry) => response(&entry),
            None => Ok(http::Response::builder()
                .status(404)
                .header("content-type", "application/json")
                .body(Bytes::from_static(
                    br#"{"code": 0, "message": "404: Not Found (not in the recording)"}"#,
                ))
                .expect("a valid response")),
        }
    }
}

impl Transport for ReplayTransport {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let result = self.answer(&request);
        Box::pin(async move { result })
    }
}

/// The API method of `method`, if Discord uses it.
fn parse_method(method: &http::Method) -> Option<Method> {
    Some(match *method {
        http::Method::GET => Method::Get,
        http::Method::POST => Method::Post,
        http::Method::PUT => Method::Put,
        http::Method::PATCH => Method::Patch,
        http::Method::DELETE => Method::Delete,
        _ => return None,
    })
}

/// The recorded response of `entry`.
fn response(entry: &RestEntry) -> Result<http::Response<Bytes>, TransportError> {
    let Some(status) = entry.status else {
        let kind = entry.error.unwrap_or(TransportErrorKind::Other);
        return Err(TransportError::new(kind, Some("recorded failure".into())));
    };
    let mut builder = http::Response::builder().status(status);
    for (name, value) in &entry.headers {
        let kept = !name.starts_with("x-ratelimit-")
            || matches!(name.as_str(), "x-ratelimit-scope" | "x-ratelimit-global");
        if kept {
            builder = builder.header(name, value);
        }
    }
    let body = match &entry.response {
        Body::Json(value) => Bytes::from(value.to_string()),
        Body::Bytes(len) => Bytes::from(vec![0; *len]),
        _ => Bytes::new(),
    };
    builder
        .body(body)
        .map_err(|error| TransportError::new(TransportErrorKind::Other, Some(Box::new(error))))
}

/// `body` as a recording would hold it, without the ID and name mapping.
fn stable_body(body: &Bytes, keep_content: bool) -> Body {
    if body.is_empty() {
        return Body::Empty;
    }
    match serde_json::from_slice::<Value>(body) {
        Ok(mut value) => {
            Redactor::stable(keep_content).redact(&mut value);
            Body::Json(value)
        }
        Err(_) => Body::Bytes(body.len()),
    }
}

/// The REST calls a bot made during a [`Replay`], and how they differ from
/// the recorded ones.
#[derive(Clone, Debug)]
pub struct ReplayReport {
    recorded: Vec<RestEntry>,
    calls: Vec<ReplayedCall>,
    started_at: Timestamp,
    keep_content: bool,
    signals: Vec<GatewayEntry>,
    sessions: BTreeMap<u32, u64>,
}

/// One way the replayed REST calls differ from the recorded ones.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum RestDifference {
    /// The recording has a call the replayed bot did not make.
    #[non_exhaustive]
    Missing {
        /// The method.
        method: Method,
        /// The route template.
        route: String,
        /// The recorded request body.
        body: Body,
    },
    /// The replayed bot made a call the recording does not have.
    #[non_exhaustive]
    Unexpected {
        /// The method.
        method: Method,
        /// The route template, or the call's path if no route matched.
        route: String,
        /// The request body.
        body: Body,
    },
    /// A call was made in both, with different bodies.
    #[non_exhaustive]
    BodyChanged {
        /// The method.
        method: Method,
        /// The route template.
        route: String,
        /// The recorded request body.
        recorded: Body,
        /// The replayed request body.
        replayed: Body,
    },
}

impl fmt::Display for RestDifference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing {
                method,
                route,
                body,
            } => {
                write!(
                    f,
                    "- {method} {route} (recorded, not made now) {}",
                    show(body)
                )
            }
            Self::Unexpected {
                method,
                route,
                body,
            } => {
                write!(
                    f,
                    "+ {method} {route} (made now, not recorded) {}",
                    show(body)
                )
            }
            Self::BodyChanged {
                method,
                route,
                recorded,
                replayed,
            } => write!(
                f,
                "~ {method} {route}\n    recorded: {}\n    replayed: {}",
                show(recorded),
                show(replayed)
            ),
        }
    }
}

fn show(body: &Body) -> String {
    match body {
        Body::Json(value) => value.to_string(),
        Body::Bytes(len) => format!("<{len} bytes>"),
        _ => "<no body>".to_owned(),
    }
}

impl ReplayReport {
    /// Every REST call the bot made during the replay, in order.
    pub fn calls(&self) -> &[ReplayedCall] {
        &self.calls
    }

    /// The calls to `method route`, in order.
    pub fn calls_to(&self, method: Method, route: &str) -> Vec<&ReplayedCall> {
        self.calls
            .iter()
            .filter(|call| call.method == method && call.route == Some(route))
            .collect()
    }

    /// The wall time the replay started at: the recording's start.
    pub fn started_at(&self) -> Timestamp {
        self.started_at
    }

    /// The Reconnect and Invalid Session frames of the recording, in
    /// order (see [`GatewayEntry::signal`]). They are not delivered to the
    /// bot; a recording of format version 1 has none.
    pub fn signals(&self) -> &[GatewayEntry] {
        &self.signals
    }

    /// How many sessions `shard` went through in the replay: 1 for a
    /// shard whose events all belong to one session, one more for every
    /// later `READY` (a new session after an Invalid Session that could
    /// not be resumed, or after a restart); 0 for a shard with no events.
    pub fn sessions(&self, shard: u32) -> u64 {
        self.sessions.get(&shard).copied().unwrap_or(0)
    }

    /// How the replayed calls differ from the recorded ones.
    ///
    /// Calls are compared per method and route, in order: the n-th
    /// replayed call to a route with the n-th recorded one, so handlers
    /// running concurrently on different routes may interleave freely.
    /// Bodies are compared after the recording-independent redaction (see
    /// [`ReplayedCall::body`]); IDs compare as they are, since the bot
    /// saw the recording's remapped IDs. Gateway routes are skipped.
    ///
    /// With a recording that did not
    /// [keep content](rda::record::RecordOptions::keep_content), texts
    /// compare by their placeholders, so a changed wording of the same
    /// length and punctuation does not show; record with content kept
    /// when the text matters.
    pub fn differences(&self) -> Vec<RestDifference> {
        let mut recorded: BTreeMap<(Method, String), VecDeque<&RestEntry>> = BTreeMap::new();
        for entry in &self.recorded {
            let route = entry
                .route
                .clone()
                .unwrap_or_else(|| "<unknown>".to_owned());
            if !GATEWAY_ROUTES.contains(&route.as_str()) {
                recorded
                    .entry((entry.method, route))
                    .or_default()
                    .push_back(entry);
            }
        }
        let mut differences = Vec::new();
        for call in &self.calls {
            let route = call.route.unwrap_or("<unknown>").to_owned();
            if GATEWAY_ROUTES.contains(&route.as_str()) {
                continue;
            }
            match recorded
                .get_mut(&(call.method, route.clone()))
                .and_then(VecDeque::pop_front)
            {
                Some(entry) => {
                    let mut expected = entry.request.clone();
                    if let Body::Json(value) = &mut expected {
                        Redactor::stable(self.keep_content).redact(value);
                    }
                    if expected != call.body {
                        differences.push(RestDifference::BodyChanged {
                            method: call.method,
                            route,
                            recorded: expected,
                            replayed: call.body.clone(),
                        });
                    }
                }
                None => differences.push(RestDifference::Unexpected {
                    method: call.method,
                    route: call.route.unwrap_or(&call.path).to_owned(),
                    body: call.body.clone(),
                }),
            }
        }
        for ((method, route), left) in recorded {
            for entry in left {
                differences.push(RestDifference::Missing {
                    method,
                    route: route.clone(),
                    body: entry.request.clone(),
                });
            }
        }
        differences
    }

    /// Panics, listing every difference, unless the replayed bot made the
    /// same REST calls as the recorded one (see
    /// [`differences`](Self::differences)).
    ///
    /// # Panics
    ///
    /// When there is a difference.
    #[track_caller]
    pub fn assert_same_rest(&self) {
        let differences = self.differences();
        if !differences.is_empty() {
            let list: Vec<String> = differences.iter().map(ToString::to_string).collect();
            panic!(
                "the replayed bot's REST calls differ from the recording ({} differences):\n{}",
                differences.len(),
                list.join("\n")
            );
        }
    }
}
