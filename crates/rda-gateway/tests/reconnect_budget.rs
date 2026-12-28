//! A shard whose connections keep failing the same way: it pauses for half
//! an hour instead of stopping, raises the alert, and starts over with a new
//! session afterwards.
// The sockets run in real time; the test waits for them in real time too.
#![allow(clippy::disallowed_methods)]

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use rda_base::metrics::{self, MetricsSink, Registry};
use rda_base::rt::BoxFuture;
use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, Mono, Sleep, SleepImpl, Wall};
use rda_gateway::shard::governor::BUDGET_EXHAUSTED_BACKOFF;
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardEvent, ShardExit, ShardOptions};
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::identify::{IdentifyError, IdentifyQueue, IdentifyRequest, MemoryIdentifyQueue};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_websockets::{CloseCode, Message, ServerBuilder, WebSocketStream};

type Server = WebSocketStream<TcpStream>;

const LIMIT: Duration = Duration::from_secs(10);

const HELLO: &str = r#"{"op":10,"s":null,"t":null,"d":{"heartbeat_interval":45000}}"#;

/// A close code Discord does not document: the governor resumes once,
/// identifies once, then pauses.
const UNKNOWN_CODE: u16 = 4999;

/// The real clock, moved forward by hand: lets the test skip the pause
/// while the sockets run in real time.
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

struct Harness {
    listener: TcpListener,
    clock: ShiftClock,
    metrics: Arc<Registry>,
    events: mpsc::Receiver<ShardEvent>,
    cancel: Cancellation,
    shard: tokio::task::JoinHandle<ShardExit>,
}

async fn start() -> Harness {
    start_with(|clock| Arc::new(MemoryIdentifyQueue::new(clock))).await
}

async fn start_with(queue: impl FnOnce(Arc<dyn Clock>) -> Arc<dyn IdentifyQueue>) -> Harness {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let session = SessionConfig::new(
        Token::new("test-token").unwrap(),
        ShardId::SINGLE,
        Intents::GUILDS,
    );
    let mut options = ShardOptions::new(session, url);
    #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
    {
        options.compression = None;
    }
    let metrics = Arc::new(Registry::new());
    options.metrics = Some(Arc::clone(&metrics) as Arc<dyn MetricsSink>);
    let clock = ShiftClock::new();
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());
    let queue = queue(Arc::clone(&shared));
    let (sender, events) = mpsc::channel(16);
    let cancel = Cancellation::new();
    let shard = tokio::spawn(task::run(options, shared, queue, sender, cancel.clone()));
    Harness {
        listener,
        clock,
        metrics,
        events,
        cancel,
        shard,
    }
}

impl Harness {
    /// The next connection. Skips the backoff and the identify pacing
    /// (5 s per IDENTIFY) in steps of a second while it waits, so the test
    /// does not wait for them in real time.
    async fn accept(&self) -> Server {
        let accepted = timeout(LIMIT, async {
            loop {
                tokio::select! {
                    accepted = self.listener.accept() => break accepted.unwrap().0,
                    () = self.clock.real.sleep(Duration::from_millis(20)) => {
                        self.clock.skip(Duration::from_secs(1));
                    }
                }
            }
        })
        .await
        .expect("the shard connects");
        ServerBuilder::new().accept(accepted).await.unwrap().1
    }

    async fn event(&mut self) -> ShardEvent {
        timeout(LIMIT, self.events.recv())
            .await
            .expect("an event")
            .expect("the shard is running")
    }

    fn exhausted_count(&self) -> Option<f64> {
        self.metrics
            .value(metrics::GATEWAY_RECONNECT_BUDGET_EXHAUSTED_TOTAL, &["0"])
    }

    /// Lets the connection identify, then closes it with the unknown code
    /// and checks the shard reconnects.
    async fn fail_once(&mut self) {
        let mut server = self.accept().await;
        send(&mut server, Message::text(HELLO)).await;
        let identify = receive_skipping_heartbeats(&mut server).await;
        assert!(identify.contains(r#""op":2"#), "{identify}");
        send(
            &mut server,
            Message::close(CloseCode::try_from(UNKNOWN_CODE).ok(), "unknown"),
        )
        .await;
        let event = self.event().await;
        assert!(
            matches!(
                event,
                ShardEvent::Disconnected {
                    code: Some(UNKNOWN_CODE),
                    will_reconnect: true,
                    ..
                }
            ),
            "{event:?}"
        );
    }

    /// Fails three connections in a row: the third uses the budget up.
    async fn use_the_budget_up(&mut self) {
        self.fail_once().await;
        self.fail_once().await;
        assert_eq!(self.exhausted_count(), None, "not yet");
        self.fail_once().await;
        let event = self.event().await;
        assert!(
            matches!(
                event,
                ShardEvent::ReconnectBudgetExhausted { retry_after, .. }
                    if retry_after == BUDGET_EXHAUSTED_BACKOFF
            ),
            "{event:?}"
        );
        assert_eq!(self.exhausted_count(), Some(1.0));
    }
}

async fn send(socket: &mut Server, message: Message) {
    poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))
        .await
        .unwrap();
    Pin::new(&mut *socket).start_send(message).unwrap();
    poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx))
        .await
        .unwrap();
}

/// The next text frame that is not a heartbeat.
async fn receive_skipping_heartbeats(socket: &mut Server) -> String {
    loop {
        let message = timeout(LIMIT, poll_fn(|cx| Pin::new(&mut *socket).poll_next(cx)))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(text) = message.as_text()
            && !text.starts_with(r#"{"op":1,"#)
        {
            return text.to_owned();
        }
    }
}

#[tokio::test]
async fn a_repeating_failure_pauses_for_half_an_hour_then_starts_over() {
    let mut harness = start().await;
    harness.use_the_budget_up().await;

    // The shard stays offline, alive, for the whole pause.
    harness
        .clock
        .skip(BUDGET_EXHAUSTED_BACKOFF - Duration::from_secs(5));
    let early = timeout(Duration::from_millis(300), harness.listener.accept()).await;
    assert!(early.is_err(), "no connection before the pause ends");
    assert!(!harness.shard.is_finished(), "the shard did not stop");

    // After the pause it identifies again, with a fresh escalation window:
    // the next failure is retried as usual instead of pausing again.
    harness.fail_once().await;
    let mut server = harness.accept().await;
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive_skipping_heartbeats(&mut server).await;
    assert!(identify.contains(r#""op":2"#), "{identify}");
    assert_eq!(harness.exhausted_count(), Some(1.0), "alerted once");

    harness.cancel.cancel();
    assert_eq!(
        timeout(LIMIT, harness.shard).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
}

/// A load balancer that takes connections and drops them, as in an outage.
#[tokio::test]
async fn connections_dropped_before_hello_keep_the_session() {
    let mut harness = start().await;
    let mut server = harness.accept().await;
    send(&mut server, Message::text(HELLO)).await;
    receive_skipping_heartbeats(&mut server).await;
    let url = harness.listener.local_addr().unwrap();
    let ready = format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"abc","resume_gateway_url":"ws://{url}","guilds":[]}}}}"#
    );
    send(&mut server, Message::text(ready)).await;
    assert!(matches!(harness.event().await, ShardEvent::Dispatch { .. }));
    drop(server);
    assert!(matches!(
        harness.event().await,
        ShardEvent::Disconnected { .. }
    ));
    for _ in 0..7 {
        drop(harness.accept().await);
        let event = harness.event().await;
        assert!(
            matches!(event, ShardEvent::Disconnected { .. }),
            "{event:?}"
        );
    }
    let mut server = harness.accept().await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive_skipping_heartbeats(&mut server).await;
    assert!(resume.contains(r#""op":6"#), "{resume}");
    assert_eq!(harness.exhausted_count(), None);
    harness.cancel.cancel();
}

/// An identify queue whose turn never comes.
#[derive(Debug)]
struct Waiting;

impl IdentifyQueue for Waiting {
    fn acquire(&self, _: IdentifyRequest) -> BoxFuture<'_, Result<(), IdentifyError>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn connections_lost_while_waiting_to_identify_do_not_pause_the_shard() {
    let mut harness = start_with(|_| Arc::new(Waiting)).await;
    for _ in 0..7 {
        let mut server = harness.accept().await;
        send(&mut server, Message::text(HELLO)).await;
        // A heartbeat, or the end of a while without one: HELLO arrived.
        let _ = timeout(
            Duration::from_millis(100),
            receive_skipping_heartbeats(&mut server),
        )
        .await;
        drop(server);
        let event = harness.event().await;
        assert!(
            matches!(event, ShardEvent::Disconnected { .. }),
            "{event:?}"
        );
    }
    harness.accept().await;
    assert_eq!(harness.exhausted_count(), None);
    harness.cancel.cancel();
}

#[tokio::test]
async fn shutdown_during_the_pause_exits_at_once() {
    let mut harness = start().await;
    harness.use_the_budget_up().await;
    harness.cancel.cancel();
    assert_eq!(
        timeout(Duration::from_secs(2), harness.shard)
            .await
            .expect("the shard does not wait for the pause to end")
            .unwrap(),
        ShardExit::Cancelled
    );
}
