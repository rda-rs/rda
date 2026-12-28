//! A real shard against the fake gateway, with zlib-stream compression.
#![cfg(feature = "gateway")]

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};
use std::time::Duration;

use rda_base::time::{
    Boot, Clock, ClockEpoch, ClockJump, ClockJumps, JumpKind, JumpSource, Mono, Sleep, Wall,
};
use rda_gateway::shard::control::{self, Reconnect, ShardControl};
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardEvent, ShardExit, ShardOptions};
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::identify::{IdentifyQueue, MemoryIdentifyQueue};
use rda_test::gateway::FakeGateway;
use tokio::sync::mpsc;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);

struct Shard {
    events: mpsc::Receiver<ShardEvent>,
    cancel: Cancellation,
    task: tokio::task::JoinHandle<ShardExit>,
}

fn spawn(gateway: &FakeGateway) -> Shard {
    spawn_with(gateway, None)
}

fn spawn_with(gateway: &FakeGateway, control: Option<ShardControl>) -> Shard {
    spawn_options(gateway, |options| options.control = control)
}

fn spawn_options(gateway: &FakeGateway, change: impl FnOnce(&mut ShardOptions)) -> Shard {
    let token = Token::new("test-token").unwrap();
    let session = SessionConfig::new(token, ShardId::SINGLE, Intents::GUILDS);
    // Default options: zlib-stream compression.
    let mut options = ShardOptions::new(session, gateway.url());
    change(&mut options);
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let queue: Arc<dyn IdentifyQueue> = Arc::new(MemoryIdentifyQueue::new(Arc::clone(&clock)));
    let (sender, events) = mpsc::channel(16);
    let cancel = Cancellation::new();
    let task = tokio::spawn(task::run(options, clock, queue, sender, cancel.clone()));
    Shard {
        events,
        cancel,
        task,
    }
}

async fn next_dispatch(events: &mut mpsc::Receiver<ShardEvent>) -> String {
    loop {
        match timeout(LIMIT, events.recv()).await.unwrap().unwrap() {
            ShardEvent::Dispatch { frame, .. } => {
                return String::from_utf8(frame.to_vec()).unwrap();
            }
            _ => continue,
        }
    }
}

#[tokio::test]
async fn a_compressed_session_survives_a_reconnect_request() {
    let gateway = FakeGateway::start().await.unwrap();
    let mut shard = spawn(&gateway);

    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    assert!(connection.is_compressed(), "query: {}", connection.query());
    connection.hello(45_000).await.unwrap();
    let identify = timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    assert!(identify.contains("test-token"));
    // The resume URL points back at the fake.
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection
        .dispatch("MESSAGE_CREATE", r#"{"id":"10"}"#)
        .await
        .unwrap();
    assert!(
        next_dispatch(&mut shard.events)
            .await
            .contains(r#""t":"READY""#)
    );
    assert!(
        next_dispatch(&mut shard.events)
            .await
            .contains(r#""id":"10""#),
        "decompressed in order"
    );

    connection.request_reconnect().await.unwrap();
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000)
    );

    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    assert!(
        connection.is_compressed(),
        "a resumed connection uses a fresh stream"
    );
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(
        resume.contains(r#""session_id":"session-1""#) && resume.contains(r#""seq":2"#),
        "{resume}"
    );
    connection.set_seq(2);
    connection.dispatch("RESUMED", "{}").await.unwrap();
    assert!(next_dispatch(&mut shard.events).await.contains("RESUMED"));

    shard.cancel.cancel();
    assert_eq!(
        timeout(LIMIT, shard.task).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
}

#[tokio::test]
async fn a_requested_reconnect_resumes_or_identifies_as_asked() {
    let gateway = FakeGateway::start().await.unwrap();
    let (handle, control) = control::channel();
    let mut shard = spawn_with(&gateway, Some(control));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    // Once the shard has read READY, it has a session to resume.
    assert!(next_dispatch(&mut shard.events).await.contains("READY"));

    // Resume: closed with 4000, so the session stays and is resumed.
    assert!(handle.reconnect(Reconnect::Resume));
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000)
    );
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(resume.contains(r#""session_id":"session-1""#), "{resume}");
    connection.set_seq(1);
    connection.dispatch("RESUMED", "{}").await.unwrap();
    assert!(next_dispatch(&mut shard.events).await.contains("RESUMED"));

    // Identify: closed with 1000, which ends the session; a new one starts.
    assert!(handle.reconnect(Reconnect::Identify));
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(1000)
    );
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();

    shard.cancel.cancel();
    assert_eq!(
        timeout(LIMIT, shard.task).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
    assert!(!handle.reconnect(Reconnect::Resume), "the shard stopped");
}

#[tokio::test]
async fn an_invalid_session_makes_the_shard_identify_again() {
    let gateway = FakeGateway::start().await.unwrap();
    let shard = spawn(&gateway);
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection.invalid_session(false).await.unwrap();
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(1000)
    );

    // After 1-5 s the shard starts a new session.
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    shard.cancel.cancel();
}

/// A real clock whose jumps the test reports by hand.
struct JumpingClock {
    real: RealClock,
    epoch: std::sync::atomic::AtomicU64,
    jumps: std::sync::Mutex<Option<mpsc::UnboundedReceiver<ClockJump>>>,
}

struct Jumps(mpsc::UnboundedReceiver<ClockJump>);

impl JumpSource for Jumps {
    fn poll_jump(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<ClockJump>> {
        self.0.poll_recv(cx)
    }
}

impl Clock for JumpingClock {
    fn mono(&self) -> Mono {
        self.real.mono()
    }
    fn wall(&self) -> Wall {
        self.real.wall()
    }
    fn boot(&self) -> Boot {
        self.real.boot()
    }
    fn sleep_until(&self, deadline: Mono) -> Sleep {
        self.real.sleep_until(deadline)
    }
    fn epoch(&self) -> ClockEpoch {
        ClockEpoch::new(self.epoch.load(Ordering::SeqCst))
    }
    fn subscribe_jumps(&self) -> ClockJumps {
        self.jumps
            .lock()
            .unwrap()
            .take()
            .map_or_else(ClockJumps::never, |receiver| {
                ClockJumps::new(Jumps(receiver))
            })
    }
}

#[tokio::test]
async fn a_forward_clock_jump_makes_the_shard_resume_at_once() {
    let gateway = FakeGateway::start().await.unwrap();
    let (report, receiver) = mpsc::unbounded_channel();
    let clock = Arc::new(JumpingClock {
        real: RealClock::new(),
        epoch: std::sync::atomic::AtomicU64::new(0),
        jumps: std::sync::Mutex::new(Some(receiver)),
    });
    let token = Token::new("test-token").unwrap();
    let session = SessionConfig::new(token, ShardId::SINGLE, Intents::GUILDS);
    let options = ShardOptions::new(session, gateway.url());
    let shared: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
    let queue: Arc<dyn IdentifyQueue> = Arc::new(MemoryIdentifyQueue::new(Arc::clone(&shared)));
    let (sender, mut events) = mpsc::channel(16);
    let cancel = Cancellation::new();
    let task = tokio::spawn(task::run(options, shared, queue, sender, cancel.clone()));

    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    // Wait until the shard took READY, so the session is resumable.
    assert!(next_dispatch(&mut events).await.contains("READY"));

    // A backward step changes nothing.
    let jump = |kind, epoch| {
        clock.epoch.store(epoch, Ordering::SeqCst);
        report
            .send(ClockJump::new(
                kind,
                Duration::from_secs(600),
                ClockEpoch::new(epoch),
            ))
            .unwrap();
    };
    jump(JumpKind::Backward, 1);
    // Forward (the machine slept): close and resume, without waiting for a
    // heartbeat (the interval is 45 s; the test limit is 10 s).
    jump(JumpKind::Forward, 2);
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000)
    );
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(resume.contains("session-1"), "{resume}");

    cancel.cancel();
    assert_eq!(
        timeout(LIMIT, task).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
}

/// Opens a plain TCP connection to the gateway and sends `bytes`.
async fn raw(gateway: &FakeGateway, bytes: &[u8]) -> tokio::net::TcpStream {
    use tokio::io::AsyncWriteExt as _;
    let address = gateway.url().trim_start_matches("ws://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(bytes).await.unwrap();
    stream
}

#[tokio::test]
async fn failed_and_silent_handshakes_are_skipped() {
    let gateway = FakeGateway::start()
        .await
        .unwrap()
        .handshake_timeout(Duration::from_millis(200));
    // An attempt given up mid-request, then one that never sends anything.
    drop(raw(&gateway, b"GET / HTTP/1.1\r\nHost: x").await);
    let _silent = raw(&gateway, b"").await;
    let uri = http::Uri::try_from(gateway.url()).unwrap();
    let builder = tokio_websockets::ClientBuilder::from_uri(uri);
    let client = builder.connect();
    let (client, server) = timeout(LIMIT, async { tokio::join!(client, gateway.accept()) })
        .await
        .expect("the valid connection is accepted behind the failed ones");
    client.unwrap();
    server.unwrap();
}

#[tokio::test]
async fn repeated_bad_handshakes_return_the_last_error() {
    let gateway = FakeGateway::start()
        .await
        .unwrap()
        .handshake_timeout(Duration::from_millis(200));
    // A request without the WebSocket upgrade headers, every time.
    let mut streams = Vec::new();
    for _ in 0..rda_test::gateway::MAX_FAILED_HANDSHAKES {
        streams.push(raw(&gateway, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n").await);
    }
    let error = timeout(LIMIT, gateway.accept())
        .await
        .expect("accept gives up instead of waiting forever")
        .unwrap_err();
    assert_ne!(error.kind(), std::io::ErrorKind::TimedOut, "{error}");

    // Clients that never send their request run into the timeout.
    for _ in 0..rda_test::gateway::MAX_FAILED_HANDSHAKES {
        streams.push(raw(&gateway, b"").await);
    }
    let error = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut, "{error}");
}

/// The next dispatch with its sequence token, which completes the event
/// when dropped.
async fn next_with_token(
    events: &mut mpsc::Receiver<ShardEvent>,
) -> (String, Option<rda_gateway::pipeline::watermark::SeqToken>) {
    loop {
        match timeout(LIMIT, events.recv()).await.unwrap().unwrap() {
            ShardEvent::Dispatch { frame, seq, .. } => {
                return (String::from_utf8(frame.to_vec()).unwrap(), seq);
            }
            _ => continue,
        }
    }
}

#[tokio::test]
async fn a_parked_session_resumes_in_a_new_shard_from_its_watermark() {
    use rda_gateway::persist::{self, SessionPark};

    let gateway = FakeGateway::start().await.unwrap();
    let park = SessionPark::new();
    let mut shard = spawn_options(&gateway, |options| options.park = Some(park.clone()));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection
        .dispatch("MESSAGE_CREATE", r#"{"id":"2"}"#)
        .await
        .unwrap();
    connection
        .dispatch("MESSAGE_CREATE", r#"{"id":"3"}"#)
        .await
        .unwrap();
    let (_, ready) = next_with_token(&mut shard.events).await;
    let (_, two) = next_with_token(&mut shard.events).await;
    // Event 3 is still being handled when the shutdown begins.
    let (_, three) = next_with_token(&mut shard.events).await;
    drop((ready, two));

    shard.cancel.cancel();
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000),
        "closed so that the session stays valid"
    );
    assert_eq!(
        timeout(LIMIT, shard.task).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
    let mut parked = park.take().expect("a resumable session is parked");
    assert_eq!(
        (parked.session_id(), parked.received_seq()),
        ("session-1", 3)
    );
    let token = Token::new("test-token").unwrap();
    let shard_id = ShardId::SINGLE;
    let record = parked.record(shard_id, Intents::GUILDS, &token, RealClock::new().mono());
    assert_eq!(record.watermark_seq, 2, "event 3 is unfinished");
    drop(three);

    let stored = persist::resume_from(
        &record,
        shard_id,
        Intents::GUILDS,
        &token,
        record.saved_at,
        persist::DEFAULT_MAX_SESSION_AGE,
    )
    .unwrap();
    let mut shard = spawn_options(&gateway, |options| options.resume = Some(stored));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(
        resume.contains(r#""session_id":"session-1""#) && resume.contains(r#""seq":2"#),
        "{resume}"
    );
    // Discord replays everything after 2.
    connection.set_seq(2);
    connection
        .dispatch("MESSAGE_CREATE", r#"{"id":"3"}"#)
        .await
        .unwrap();
    connection.dispatch("RESUMED", "{}").await.unwrap();
    let (replayed, token) = next_with_token(&mut shard.events).await;
    assert!(replayed.contains(r#""id":"3""#), "{replayed}");
    let token = token.unwrap();
    assert_eq!(
        (token.epoch(), token.seq()),
        (1, 3),
        "the old session epoch"
    );
    assert!(next_dispatch(&mut shard.events).await.contains("RESUMED"));
    shard.cancel.cancel();
    timeout(LIMIT, shard.task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_shard_stopped_before_the_replay_still_knows_what_was_received() {
    use rda_gateway::persist::{SessionPark, StoredSession};

    let gateway = FakeGateway::start().await.unwrap();
    let park = SessionPark::new();
    let mut stored = StoredSession::new("session-1", None, 2, 1);
    // An earlier process received events 3 to 5 and did not finish them all.
    stored.received_seq = 5;
    let shard = spawn_options(&gateway, |options| {
        options.resume = Some(stored);
        options.park = Some(park.clone());
    });
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    shard.cancel.cancel();
    timeout(LIMIT, shard.task).await.unwrap().unwrap();
    let mut parked = park.take().expect("a resumable session is parked");
    assert_eq!(parked.watermark(RealClock::new().mono()), 2);
    assert_eq!(parked.received_seq(), 5, "3 to 5 may have been handled");
}

/// Collects what a shard shows its frame tap.
#[derive(Debug, Default)]
struct Tapped(std::sync::Mutex<Vec<(u32, String)>>);

impl task::FrameTap for Tapped {
    fn dispatch(&self, shard: u32, frame: &bytes::Bytes) {
        self.0
            .lock()
            .unwrap()
            .push((shard, String::from_utf8_lossy(frame).into_owned()));
    }

    fn control(&self, shard: u32, frame: &bytes::Bytes) {
        self.0
            .lock()
            .unwrap()
            .push((shard, format!("control {}", String::from_utf8_lossy(frame))));
    }
}

impl Tapped {
    /// Waits until the tap saw `count` frames; returns them.
    async fn wait_for(&self, count: usize) -> Vec<(u32, String)> {
        timeout(LIMIT, async {
            loop {
                let seen = self.0.lock().unwrap().clone();
                if seen.len() >= count {
                    return seen;
                }
                RealClock::new().sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the tap sees the frames")
    }
}

#[tokio::test]
async fn the_frame_tap_sees_reconnect_and_invalid_session_frames() {
    let gateway = FakeGateway::start().await.unwrap();
    let tapped = Arc::new(Tapped::default());
    let tap: Arc<dyn task::FrameTap> = Arc::clone(&tapped) as _;
    let mut shard = spawn_options(&gateway, |options| options.tap = Some(tap));

    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    next_dispatch(&mut shard.events).await;
    connection.request_reconnect().await.unwrap();
    // The shard reconnects and resumes, where the next signal arrives.
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    connection.invalid_session(false).await.unwrap();

    let tapped = tapped.wait_for(3).await;
    assert!(tapped[0].1.contains(r#""t":"READY""#), "{tapped:?}");
    assert!(tapped[1].1.starts_with("control "), "{tapped:?}");
    assert!(tapped[1].1.contains(r#""op":7"#), "{tapped:?}");
    assert_eq!(tapped[1].0, 0);
    assert!(tapped[2].1.starts_with("control "), "{tapped:?}");
    assert!(tapped[2].1.contains(r#""op":9"#), "{tapped:?}");
    assert!(tapped[2].1.contains("false"), "{tapped:?}");
    shard.cancel.cancel();
    timeout(LIMIT, shard.task).await.unwrap().unwrap();
}

#[tokio::test]
async fn the_frame_tap_sees_every_dispatch_decompressed_and_in_order() {
    let gateway = FakeGateway::start().await.unwrap();
    let tapped = Arc::new(Tapped::default());
    let tap: Arc<dyn task::FrameTap> = Arc::clone(&tapped) as _;
    let mut shard = spawn_options(&gateway, |options| options.tap = Some(tap));

    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    assert!(connection.is_compressed());
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    connection
        .dispatch("MESSAGE_CREATE", r#"{"id":"10"}"#)
        .await
        .unwrap();
    next_dispatch(&mut shard.events).await;
    next_dispatch(&mut shard.events).await;

    let tapped = tapped.0.lock().unwrap().clone();
    assert_eq!(tapped.len(), 2, "HELLO is not a dispatch: {tapped:?}");
    assert!(tapped[0].1.contains(r#""t":"READY""#), "{tapped:?}");
    assert!(tapped[1].1.contains(r#""id":"10""#), "{tapped:?}");
    assert!(tapped.iter().all(|(shard, _)| *shard == 0));
    shard.cancel.cancel();
    timeout(LIMIT, shard.task).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_stopped_shard_ends_its_session_and_parks_nothing() {
    use rda_gateway::persist::SessionPark;

    let gateway = FakeGateway::start().await.unwrap();
    let park = SessionPark::new();
    let (handle, control) = control::channel();
    let mut shard = spawn_options(&gateway, |options| {
        options.park = Some(park.clone());
        options.control = Some(control);
    });
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    assert!(
        next_dispatch(&mut shard.events)
            .await
            .contains(r#""t":"READY""#)
    );

    assert!(handle.stop(), "the shard was running");
    assert_eq!(
        timeout(LIMIT, connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(1000),
        "closed so that the session cannot be resumed"
    );
    assert!(
        matches!(
            timeout(LIMIT, shard.task).await.unwrap().unwrap(),
            ShardExit::Stopped { epoch: 1, .. }
        ),
        "stopped in its first session"
    );
    assert!(park.take().is_none(), "a stopped shard parks nothing");
    assert!(handle.is_closed());
    assert!(!handle.stop(), "nothing left to stop");
}

#[tokio::test]
async fn a_shard_stopped_while_offline_exits_without_connecting() {
    let gateway = FakeGateway::start().await.unwrap();
    let (handle, control) = control::channel();
    let shard = spawn_with(&gateway, Some(control));
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    // Discord ends the connection; the shard waits to reconnect.
    connection.close(4000, "unknown error").await.unwrap();
    handle.stop();
    assert!(matches!(
        timeout(LIMIT, shard.task).await.unwrap().unwrap(),
        ShardExit::Stopped { .. }
    ));
}
