//! The shard IO task against a local fake gateway.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use rda_base::time::{Clock, JumpKind, Wall};
use rda_gateway::pipeline::budget::ByteBudget;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::interaction;
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardEvent, ShardExit, ShardOptions};
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::identify::{IdentifyQueue, MemoryIdentifyQueue};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_websockets::{CloseCode, Message, ServerBuilder, WebSocketStream};

type Server = WebSocketStream<TcpStream>;

const LIMIT: Duration = Duration::from_secs(10);

async fn accept(listener: &TcpListener) -> Server {
    let (stream, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
    ServerBuilder::new().accept(stream).await.unwrap().1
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

/// The next text frame the shard sent.
async fn receive(socket: &mut Server) -> String {
    loop {
        let message = timeout(LIMIT, poll_fn(|cx| Pin::new(&mut *socket).poll_next(cx)))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(text) = message.as_text() {
            return text.to_owned();
        }
    }
}

struct Harness {
    listener: TcpListener,
    events: mpsc::Receiver<ShardEvent>,
    cancel: Cancellation,
    shard: tokio::task::JoinHandle<ShardExit>,
}

async fn start() -> Harness {
    start_with(|_| {}).await
}

async fn start_with(configure: impl FnOnce(&mut ShardOptions)) -> Harness {
    start_on(Arc::new(RealClock::new()), configure).await
}

async fn start_on(clock: Arc<dyn Clock>, configure: impl FnOnce(&mut ShardOptions)) -> Harness {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let token = Token::new("test-token").unwrap();
    let session = SessionConfig::new(token, ShardId::SINGLE, Intents::GUILDS);
    let mut options = ShardOptions::new(session, url);
    #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
    {
        options.compression = None;
    }
    configure(&mut options);
    let queue: Arc<dyn IdentifyQueue> = Arc::new(MemoryIdentifyQueue::new(Arc::clone(&clock)));
    let (sender, events) = mpsc::channel(16);
    let cancel = Cancellation::new();
    let shard = tokio::spawn(task::run(options, clock, queue, sender, cancel.clone()));
    Harness {
        listener,
        events,
        cancel,
        shard,
    }
}

/// The next text frame that is not a heartbeat. The first heartbeat comes
/// after a random share of the interval (it can be almost immediate), so
/// tests that look for other frames skip it.
async fn receive_skipping_heartbeats(socket: &mut Server) -> String {
    loop {
        let text = receive(socket).await;
        if !text.starts_with(r#"{"op":1,"#) {
            return text;
        }
    }
}

const HELLO: &str = r#"{"op":10,"s":null,"t":null,"d":{"heartbeat_interval":45000}}"#;

#[tokio::test]
async fn identifies_then_resumes_after_a_reconnect_request() {
    let mut harness = start().await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive(&mut server).await;
    assert!(
        identify.contains(r#""op":2"#) && identify.contains("test-token"),
        "{identify}"
    );

    // A resume URL nothing listens on.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = closed.local_addr().unwrap();
    drop(closed);
    let ready = format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"abc","resume_gateway_url":"ws://{dead}","guilds":[]}}}}"#
    );
    send(&mut server, Message::text(ready.clone())).await;
    let event = timeout(LIMIT, harness.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event, ShardEvent::Dispatch { ref frame, ref seq, .. }
            if frame == ready.as_bytes() && seq.as_ref().map(|token| token.seq()) == Some(1))
    );

    // Op 7: the shard closes and reconnects. Nothing listens on the resume
    // URL from READY, so the connect fails, the resume URL is dropped, and the
    // shard resumes against the base URL.
    send(&mut server, Message::text(r#"{"op":7,"d":null}"#)).await;
    let event = timeout(LIMIT, harness.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            event,
            ShardEvent::Disconnected {
                code: None,
                will_reconnect: true,
                ..
            }
        ),
        "{event:?}"
    );
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive(&mut server).await;
    assert!(
        resume.contains(r#""op":6"#)
            && resume.contains(r#""session_id":"abc""#)
            && resume.contains(r#""seq":1"#),
        "{resume}"
    );

    harness.cancel.cancel();
    assert_eq!(
        timeout(LIMIT, harness.shard).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
}

/// Panics for as many `TYPING_START`s as it holds.
#[derive(Debug)]
struct BrokenTap(std::sync::atomic::AtomicI32);

impl task::FrameTap for BrokenTap {
    fn dispatch(&self, _shard: u32, frame: &bytes::Bytes) {
        let typing = frame.windows(12).any(|part| part == b"TYPING_START");
        assert!(
            !typing || self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) <= 0,
            "the tap broke"
        );
    }
}

const TYPING: &str = r#"{"op":0,"s":2,"t":"TYPING_START","d":{}}"#;

/// A shard connected up to its READY, whose tap panics `panics` times.
async fn start_with_broken_tap(
    panics: i32,
    registry: &Arc<rda_base::metrics::Registry>,
) -> (Harness, Server) {
    let mut harness = start_with(|options| {
        options.metrics = Some(registry.clone());
        options.tap = Some(Arc::new(BrokenTap(panics.into())));
    })
    .await;
    let address = harness.listener.local_addr().unwrap();
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive_skipping_heartbeats(&mut server).await;
    let ready = format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"abc","resume_gateway_url":"ws://{address}","guilds":[]}}}}"#
    );
    send(&mut server, Message::text(ready)).await;
    let event = timeout(LIMIT, harness.events.recv()).await.unwrap();
    assert!(
        matches!(event, Some(ShardEvent::Dispatch { .. })),
        "{event:?}"
    );
    (harness, server)
}

/// Sends the event that makes the tap panic. Returns the connection the
/// shard resumes on, and the sequence number it resumes after.
async fn resume_after_panic(harness: &mut Harness, mut server: Server) -> (Server, u64) {
    send(&mut server, Message::text(TYPING)).await;
    let event = timeout(LIMIT, harness.events.recv()).await.unwrap();
    assert!(
        matches!(
            event,
            Some(ShardEvent::Disconnected {
                code: None,
                will_reconnect: true,
                ..
            })
        ),
        "{event:?}"
    );
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive_skipping_heartbeats(&mut server).await;
    let resume: serde_json::Value = serde_json::from_str(&resume).unwrap();
    assert_eq!(resume["op"], 6, "{resume}");
    assert_eq!(resume["d"]["session_id"], "abc");
    let seq = resume["d"]["seq"].as_u64().unwrap();
    (server, seq)
}

#[tokio::test]
async fn an_event_interrupted_by_a_panic_comes_again_on_a_new_connection() {
    let registry = Arc::new(rda_base::metrics::Registry::new());
    let (mut harness, server) = start_with_broken_tap(1, &registry).await;
    let (mut server, after) = resume_after_panic(&mut harness, server).await;
    assert_eq!(after, 1, "the consumer never got event 2");
    assert_eq!(
        registry.value(rda_base::metrics::TASK_RESTARTS_TOTAL, &["shard"]),
        Some(1.0)
    );
    send(&mut server, Message::text(TYPING)).await;
    let event = timeout(LIMIT, harness.events.recv()).await.unwrap();
    assert!(
        matches!(&event, Some(ShardEvent::Dispatch { seq: Some(seq), .. }) if seq.seq() == 2),
        "{event:?}"
    );
    harness.cancel.cancel();
    assert_eq!(
        timeout(LIMIT, harness.shard).await.unwrap().unwrap(),
        ShardExit::Cancelled
    );
}

#[tokio::test]
async fn an_event_that_panics_again_is_left_out() {
    let registry = Arc::new(rda_base::metrics::Registry::new());
    let (mut harness, server) = start_with_broken_tap(2, &registry).await;
    let (server, after) = resume_after_panic(&mut harness, server).await;
    assert_eq!(after, 1);
    let (_server, after) = resume_after_panic(&mut harness, server).await;
    assert_eq!(after, 2, "it is not asked for a third time");
    harness.cancel.cancel();
}

/// Panics for the first event it sees.
#[derive(Debug)]
struct BrokenOnce(std::sync::atomic::AtomicBool);

impl task::FrameTap for BrokenOnce {
    fn dispatch(&self, _shard: u32, _frame: &bytes::Bytes) {
        let broken = self.0.swap(false, std::sync::atomic::Ordering::Relaxed);
        assert!(!broken, "the tap broke");
    }
}

#[tokio::test]
async fn a_session_whose_ready_was_lost_in_a_panic_is_not_resumed() {
    let harness = start_with(|options| {
        options.tap = Some(Arc::new(BrokenOnce(true.into())));
    })
    .await;
    let address = harness.listener.local_addr().unwrap();
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive_skipping_heartbeats(&mut server).await;
    let ready = format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"abc","resume_gateway_url":"ws://{address}","guilds":[]}}}}"#
    );
    send(&mut server, Message::text(ready)).await;
    // The consumer needs a READY, which only a new session brings.
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive_skipping_heartbeats(&mut server).await;
    assert!(identify.contains(r#""op":2"#), "{identify}");
    harness.cancel.cancel();
}

#[tokio::test]
async fn a_clock_correction_keeps_the_connection_and_a_suspend_replaces_it() {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let mut harness = start_on(Arc::new(clock.clone()), |_| {}).await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive_skipping_heartbeats(&mut server).await;
    clock.jump_wall(JumpKind::Forward, Duration::from_millis(400));
    let ended = timeout(Duration::from_millis(300), harness.events.recv()).await;
    assert!(ended.is_err(), "{ended:?}");
    clock.jump_wall(JumpKind::Forward, Duration::from_secs(60));
    let ended = timeout(LIMIT, harness.events.recv()).await.unwrap();
    assert!(
        matches!(ended, Some(ShardEvent::Disconnected { .. })),
        "{ended:?}"
    );
    harness.cancel.cancel();
}

#[tokio::test]
async fn an_invalid_token_stops_the_shard() {
    let mut harness = start().await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    send(
        &mut server,
        Message::close(CloseCode::try_from(4004).ok(), "Authentication failed."),
    )
    .await;
    let event = timeout(LIMIT, harness.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(
            event,
            ShardEvent::Disconnected {
                code: Some(4004),
                will_reconnect: false,
                ..
            }
        ),
        "{event:?}"
    );
    let exit = timeout(LIMIT, harness.shard).await.unwrap().unwrap();
    assert_eq!(exit, ShardExit::Fatal(FatalReason::TokenInvalid));
}

#[tokio::test]
async fn a_full_budget_closes_and_resumes_after_the_consumer_caught_up() {
    let mut harness = start_with(|options| {
        options.max_message = 512 * 1024;
        options.budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 512 * 1024)
            .unwrap();
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    let big = |seq: u32| {
        format!(
            r#"{{"op":0,"s":{seq},"t":"X","d":"{}"}}"#,
            "a".repeat(400 * 1024)
        )
    };
    send(&mut server, Message::text(big(2))).await;
    send(&mut server, Message::text(big(3))).await;
    send(&mut server, Message::text(big(4))).await;

    // Frames 1-3 fit the 1 MiB budget, frame 4 does not: the shard closes
    // with 4000 to keep the session.
    let close = loop {
        let message = timeout(LIMIT, poll_fn(|cx| Pin::new(&mut server).poll_next(cx)))
            .await
            .unwrap();
        match message {
            Some(Ok(message)) if message.is_close() => break message,
            Some(Ok(_)) => {}
            other => panic!("expected a close frame, got {other:?}"),
        }
    };
    assert_eq!(
        close.as_close().map(|(code, _)| u16::from(code)),
        Some(4000)
    );

    // The consumer catches up: dropping the frames releases the budget.
    let mut seen = Vec::new();
    while let Some(event) = timeout(LIMIT, harness.events.recv()).await.unwrap() {
        match event {
            ShardEvent::Dispatch { frame, .. } => seen.push(frame.len()),
            ShardEvent::Disconnected { .. } => break,
            _ => {}
        }
    }
    assert_eq!(
        seen.len(),
        3,
        "the frame that did not fit was not handed on"
    );

    // The resume asks for everything after the last frame handed on.
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive(&mut server).await;
    assert!(
        resume.contains(r#""op":6"#) && resume.contains(r#""seq":3"#),
        "{resume}"
    );
    harness.cancel.cancel();
}

#[tokio::test]
async fn a_new_session_is_taken_even_when_the_budget_is_full() {
    let budget = ByteBudget::new(1024 * 1024)
        .unwrap()
        .shard(1024 * 1024, 512 * 1024)
        .unwrap();
    let mut harness = start_with(|options| {
        options.max_message = 512 * 1024;
        options.budget = budget.clone();
    })
    .await;
    let taken = budget.try_charge(1024 * 1024).unwrap();
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    loop {
        match timeout(LIMIT, harness.events.recv()).await.unwrap() {
            Some(ShardEvent::Dispatch { .. }) => break,
            Some(ShardEvent::Disconnected { .. }) | None => panic!("the session start was lost"),
            Some(_) => {}
        }
    }
    drop(taken);
    harness.cancel.cancel();
}

#[tokio::test]
async fn a_message_waits_for_room_in_the_budget_without_a_reconnect() {
    let mut harness = start_with(|options| {
        options.max_message = 512 * 1024;
        options.budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 512 * 1024)
            .unwrap();
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    // Two of these fit the budget at a time. They are sent beside the
    // consumer: the sender may have to wait until the shard reads again.
    let mut server = tokio::spawn(async move {
        for seq in 2..=7 {
            let event = format!(
                r#"{{"op":0,"s":{seq},"t":"X","d":"{}"}}"#,
                "a".repeat(400 * 1024)
            );
            send(&mut server, Message::text(event)).await;
        }
        // A heartbeat may come at any time; only a close ends this.
        while let Some(Ok(message)) = poll_fn(|cx| Pin::new(&mut server).poll_next(cx)).await {
            if message.is_close() {
                break;
            }
        }
    });
    // The consumer starts late, and holds one frame while it takes the next.
    let early = timeout(Duration::from_millis(300), &mut server).await;
    assert!(early.is_err(), "the shard must not close at once");
    let mut order = Vec::new();
    let mut kept = None;
    while order.len() < 7 {
        match timeout(LIMIT, harness.events.recv()).await.unwrap() {
            Some(ShardEvent::Dispatch {
                frame, charge, seq, ..
            }) => {
                order.push(seq.expect("a dispatch has a number").seq());
                kept = Some((frame, charge));
            }
            Some(ShardEvent::Disconnected { .. }) | None => panic!("the shard reconnected"),
            Some(_) => {}
        }
    }
    drop(kept);
    assert_eq!(order, [1, 2, 3, 4, 5, 6, 7], "each once and in order");
    harness.cancel.cancel();
}

#[tokio::test]
async fn a_full_event_channel_keeps_the_shard_offline_until_half_of_it_is_free() {
    let registry = Arc::new(rda_base::metrics::Registry::new());
    let mut harness = start_with(|options| options.metrics = Some(registry.clone())).await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    // Repeated, and one that skips a number.
    for seq in [1, 3] {
        let event = format!(r#"{{"op":0,"s":{seq},"t":"X","d":{{}}}}"#);
        send(&mut server, Message::text(event)).await;
    }
    // Small events: they fill the channel (16) far below the byte budget.
    for seq in 4..=22 {
        let event = format!(r#"{{"op":0,"s":{seq},"t":"X","d":{{}}}}"#);
        send(&mut server, Message::text(event)).await;
    }
    // The shard closes with 4000.
    while let Some(Ok(message)) = timeout(LIMIT, poll_fn(|cx| Pin::new(&mut server).poll_next(cx)))
        .await
        .unwrap()
    {
        if message.is_close() {
            break;
        }
    }
    drop(server);
    let early = timeout(Duration::from_millis(300), accept(&harness.listener)).await;
    assert!(early.is_err(), "it must not resume into a full channel");
    let level = || registry.value(rda_base::metrics::GATEWAY_BACKPRESSURE_LEVEL, &["0"]);
    assert_eq!(level(), Some(4.0), "offline until the consumer caught up");
    // Half of the channel, and the place the waiting `Disconnected` event
    // takes as soon as there is one.
    for _ in 0..9 {
        timeout(LIMIT, harness.events.recv()).await.unwrap();
    }
    use rda_base::metrics as names;
    for name in [
        names::GATEWAY_SEQ_GAPS_TOTAL,
        names::GATEWAY_SEQ_DUPLICATES_TOTAL,
        names::GATEWAY_BACKPRESSURE_RESUMES_TOTAL,
    ] {
        assert_eq!(registry.value(name, &["0"]), Some(1.0), "{name}");
    }
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive_skipping_heartbeats(&mut server).await;
    assert!(resume.contains(r#""op":6"#), "{resume}");
    assert_eq!(level(), Some(5.0), "caught up and resuming");
    let resumed = r#"{"op":0,"s":23,"t":"RESUMED","d":{}}"#;
    send(&mut server, Message::text(resumed)).await;
    timeout(LIMIT, async {
        while level() != Some(0.0) {
            RealClock::new().sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the level goes back to 0");
    harness.cancel.cancel();
}

/// The shard of a session that is `Connected`, and the server's side of it.
async fn connected(harness: &mut Harness) -> Server {
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive_skipping_heartbeats(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    server
}

/// Sends dispatches `seqs`, all in the socket before the shard runs.
async fn send_burst(server: &mut Server, seqs: std::ops::RangeInclusive<u64>) {
    for seq in seqs {
        poll_fn(|cx| Pin::new(&mut *server).poll_ready(cx))
            .await
            .unwrap();
        let event = format!(r#"{{"op":0,"s":{seq},"t":"X","d":{{}}}}"#);
        Pin::new(&mut *server)
            .start_send(Message::text(event))
            .unwrap();
    }
    poll_fn(|cx| Pin::new(&mut *server).poll_flush(cx))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_burst_larger_than_the_event_channel_waits_for_the_consumer() {
    // One thread runs the shard and its consumer: while the shard reads
    // what is buffered, the consumer cannot run.
    let mut harness = start().await;
    let mut server = connected(&mut harness).await;
    send_burst(&mut server, 2..=1000).await;
    let mut next = 1;
    while next <= 1000 {
        let event = timeout(LIMIT, harness.events.recv())
            .await
            .unwrap()
            .unwrap();
        let ShardEvent::Dispatch { seq, .. } = &event else {
            panic!("the shard gave up at event {next}: {event:?}");
        };
        assert_eq!(seq.as_ref().map(|token| token.seq()), Some(next));
        next += 1;
    }
    harness.cancel.cancel();
}

#[tokio::test]
async fn a_shard_waiting_for_its_consumer_stops_when_the_consumer_is_gone() {
    let mut harness = start().await;
    let mut server = connected(&mut harness).await;
    send_burst(&mut server, 2..=40).await;
    // Let the shard fill the channel.
    RealClock::new().sleep(Duration::from_millis(200)).await;
    assert_eq!(harness.events.len(), 16);
    drop(harness.events);
    assert_eq!(
        timeout(LIMIT, harness.shard).await.unwrap().unwrap(),
        ShardExit::EventsClosed
    );
}

/// Runs a shard against `url`, which refuses it, until its first
/// connection failed; the metrics it reported.
async fn metrics_of_a_failed_connection(url: String) -> Arc<rda_base::metrics::Registry> {
    let registry = Arc::new(rda_base::metrics::Registry::new());
    let mut harness = start_with(|options| {
        options.gateway_url = url;
        options.metrics = Some(registry.clone());
    })
    .await;
    let event = timeout(LIMIT, harness.events.recv()).await.unwrap();
    assert!(
        matches!(event, Some(ShardEvent::Disconnected { .. })),
        "{event:?}"
    );
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
    registry
}

#[tokio::test]
async fn a_failed_name_lookup_is_counted() {
    use rda_base::metrics;

    // A label of more than 63 characters cannot be looked up, whatever the
    // network of the machine answers.
    let url = format!("ws://{}.invalid", "a".repeat(64));
    let registry = metrics_of_a_failed_connection(url).await;
    assert_eq!(registry.value(metrics::DNS_FAILURES_TOTAL, &[]), Some(1.0));
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
#[tokio::test]
async fn a_failed_tls_handshake_is_counted_by_kind() {
    use rda_base::metrics;

    // A server that answers in plain text, like some proxies do.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("wss://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        stream.readable().await.unwrap();
        // The client's greeting is read, so closing does not reset the
        // connection before the answer arrived.
        let _ = stream.try_read(&mut [0; 4096]);
        let answer = b"HTTP/1.1 400 Bad Request\r\n\r\n";
        assert_eq!(stream.try_write(answer).unwrap(), answer.len());
        stream
    });
    let registry = metrics_of_a_failed_connection(url).await;
    assert_eq!(
        registry.value(metrics::TLS_FAILURES_TOTAL, &["protocol"]),
        Some(1.0)
    );
    assert_eq!(registry.value(metrics::DNS_FAILURES_TOTAL, &[]), None);
    drop(server);
}

#[tokio::test]
async fn interactions_bypass_the_event_channel_and_are_shed_when_their_channel_is_full() {
    let (interactions, mut interaction_frames) = interaction::channel(1);
    let shed = interactions.clone();
    let mut harness = start_with(move |options| options.interactions = Some(interactions)).await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    for seq in 2..=3 {
        let interaction = format!(r#"{{"op":0,"s":{seq},"t":"INTERACTION_CREATE","d":{{}}}}"#);
        send(&mut server, Message::text(interaction)).await;
    }
    send(
        &mut server,
        Message::text(r#"{"op":0,"s":4,"t":"X","d":{}}"#),
    )
    .await;

    let mut seqs = Vec::new();
    while seqs.len() < 2 {
        match timeout(LIMIT, harness.events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            ShardEvent::Dispatch { seq, .. } => seqs.push(seq.map(|token| token.seq())),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(
        seqs,
        [Some(1), Some(4)],
        "interactions do not use the event channel"
    );
    let first = timeout(LIMIT, interaction_frames.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (first.shard, first.seq.as_ref().map(|token| token.seq())),
        (0, Some(2))
    );
    assert_eq!(
        shed.shed(),
        1,
        "the second interaction found the channel full"
    );
    harness.cancel.cancel();
}

#[tokio::test]
async fn commands_go_out_on_a_connected_session_and_the_presence_survives_reconnects() {
    use rda_gateway::shard::command::{BotActivity, BotPresence, MemberRequest};
    use rda_gateway::shard::control;
    use rda_gateway::shard::outbound::GatewayCommandError;
    use rda_model::id::GuildId;

    let (handle, control) = control::channel();
    let mut harness = start_with(|options| {
        options.control = Some(control);
        options.session.presence =
            Some(BotPresence::online().activity(BotActivity::playing("chess")));
    })
    .await;
    let mut server = accept(&harness.listener).await;
    let request = MemberRequest::query(GuildId::new(41).unwrap(), "ann", 5).nonce("n1");
    // Not connected yet: a member request has no session to go on.
    assert_eq!(
        handle.request_members(&request).await,
        Err(GatewayCommandError::SessionInactive)
    );
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive_skipping_heartbeats(&mut server).await;
    assert!(
        identify.contains(r#""presence":{"#) && identify.contains(r#""name":"chess""#),
        "{identify}"
    );
    send(
        &mut server,
        Message::text(
            r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"ws://127.0.0.1:1","guilds":[]}}"#,
        ),
    )
    .await;
    timeout(LIMIT, harness.events.recv())
        .await
        .unwrap()
        .unwrap();

    handle.request_members(&request).await.unwrap();
    let sent = receive_skipping_heartbeats(&mut server).await;
    assert!(
        sent.contains(r#""op":8"#) && sent.contains(r#""nonce":"n1""#),
        "{sent}"
    );
    handle
        .set_presence(BotPresence::online().activity(BotActivity::watching("the logs")))
        .await
        .unwrap();
    let sent = receive_skipping_heartbeats(&mut server).await;
    assert!(
        sent.contains(r#""op":3"#) && sent.contains("the logs"),
        "{sent}"
    );

    // A new session identifies with the presence set last.
    send(&mut server, Message::text(r#"{"op":9,"d":false}"#)).await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive_skipping_heartbeats(&mut server).await;
    assert!(
        identify.contains(r#""op":2"#) && identify.contains("the logs"),
        "{identify}"
    );

    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
    assert_eq!(
        handle.set_presence(BotPresence::online()).await,
        Err(GatewayCommandError::ShardStopped)
    );
}

#[tokio::test]
async fn a_session_of_an_earlier_process_gets_the_configured_presence() {
    use rda_gateway::persist::StoredSession;
    use rda_gateway::shard::command::BotPresence;

    let harness = start_with(|options| {
        options.session.presence = Some(BotPresence::online().playing("chess"));
        options.resume = Some(StoredSession::new("abc", None, 5, 1));
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive_skipping_heartbeats(&mut server).await;
    assert!(resume.contains(r#""op":6"#), "{resume}");
    send(
        &mut server,
        Message::text(r#"{"op":0,"s":6,"t":"RESUMED","d":{}}"#),
    )
    .await;
    let presence = receive_skipping_heartbeats(&mut server).await;
    assert!(
        presence.contains(r#""op":3"#) && presence.contains("chess"),
        "{presence}"
    );
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
}

#[tokio::test]
async fn an_open_overlap_drops_repeated_dispatches_and_epochs_start_at_the_base() {
    let overlap = rda_gateway::shard::overlap::Overlap::new(
        Arc::new(RealClock::new()),
        Duration::from_secs(30),
    );
    // A dispatch the other generation already delivered.
    let earlier = r#"{"op":0,"s":77,"t":"MESSAGE_CREATE","d":{"id":"5"}}"#;
    overlap.open();
    assert!(rda_gateway::shard::overlap::FrameFilter::admit(
        &overlap,
        3,
        earlier.as_bytes()
    ));
    let filter = overlap.clone();
    let mut harness = start_with(move |options| {
        options.filter = Some(Arc::new(filter));
        options.epoch_base = 1 << 16;
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    let repeat = r#"{"op":0,"s":2,"t":"MESSAGE_CREATE","d":{"id":"5"}}"#;
    send(&mut server, Message::text(repeat)).await;
    let fresh = r#"{"op":0,"s":3,"t":"MESSAGE_CREATE","d":{"id":"6"}}"#;
    send(&mut server, Message::text(fresh)).await;

    let mut seen = Vec::new();
    while seen.len() < 2 {
        match timeout(LIMIT, harness.events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            ShardEvent::Dispatch { seq, .. } => {
                let token = seq.unwrap();
                seen.push((token.epoch(), token.seq()));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(
        seen,
        [((1 << 16) + 1, 1), ((1 << 16) + 1, 3)],
        "the repeat is dropped; the first session's epoch is above the base"
    );
    harness.cancel.cancel();
}

/// The next event that is a dispatch or a disconnect, as a sequence number
/// (`None` for a disconnect).
async fn next_seq_or_disconnect(events: &mut mpsc::Receiver<ShardEvent>) -> Option<u64> {
    loop {
        match timeout(LIMIT, events.recv()).await.unwrap().unwrap() {
            ShardEvent::Dispatch { seq: Some(seq), .. } => return Some(seq.seq()),
            ShardEvent::Disconnected { .. } => return None,
            _ => {}
        }
    }
}

#[tokio::test]
async fn an_uncompressed_dispatch_over_the_limit_is_dropped_and_the_connection_goes_on() {
    use rda_base::metrics::{self, MetricsSink, Registry};

    let registry = Arc::new(Registry::new());
    let mut harness = start_with(|options| {
        options.max_message = 1024;
        options.metrics = Some(Arc::clone(&registry) as Arc<dyn MetricsSink>);
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    // Over the limit, but within what the socket accepts.
    let big = format!(
        r#"{{"t":"MESSAGE_CREATE","s":2,"op":0,"d":{{"content":"{}"}}}}"#,
        "a".repeat(1500)
    );
    send(&mut server, Message::text(big)).await;
    send(
        &mut server,
        Message::text(r#"{"t":"TYPING_START","s":3,"op":0,"d":{}}"#),
    )
    .await;
    let mut seqs = Vec::new();
    while seqs.last() != Some(&3) {
        let seq = next_seq_or_disconnect(&mut harness.events).await;
        seqs.push(seq.expect("the shard reconnected"));
    }
    assert_eq!(seqs, [1, 3], "the oversized dispatch was dropped");
    assert_eq!(
        registry.value(metrics::GATEWAY_OVERSIZED_TOTAL, &["MESSAGE_CREATE"]),
        Some(1.0)
    );
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_ready_over_the_limit_stops_the_shard_instead_of_identifying_again() {
    let mut harness = start_with(|options| options.max_message = 1024).await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"abc","resume_gateway_url":"","guilds":[],"pad":"{}"}}}}"#,
        "a".repeat(1500)
    );
    send(&mut server, Message::text(ready)).await;
    let exit = timeout(LIMIT, &mut harness.shard).await.unwrap().unwrap();
    assert_eq!(exit, ShardExit::Fatal(FatalReason::ReadyTooLarge));
}

#[tokio::test]
async fn a_dropped_uncompressed_guild_create_reports_its_guild() {
    use rda_gateway::shard::task::OversizedMessage;
    use rda_model::gateway::EventKind;
    use rda_model::id::GuildId;

    let mut harness = start_with(|options| options.max_message = 1024).await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    let big = format!(
        r#"{{"t":"GUILD_CREATE","s":2,"op":0,"d":{{"name":"{}","id":"41771983423143937"}}}}"#,
        "a".repeat(1500)
    );
    let size = big.len();
    send(&mut server, Message::text(big)).await;
    let dropped = loop {
        match timeout(LIMIT, harness.events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            ShardEvent::Oversized(dropped) => break dropped,
            ShardEvent::Dispatch { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    };
    let OversizedMessage {
        event,
        guild_id,
        bytes,
        ..
    } = dropped;
    assert_eq!(event, Some(EventKind::GuildCreate));
    assert_eq!(guild_id, GuildId::new(41_771_983_423_143_937));
    assert_eq!(bytes, size);
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
}

#[tokio::test]
async fn an_uncompressed_dispatch_the_socket_refuses_starts_a_new_session() {
    use rda_base::metrics::{self, MetricsSink, Registry};

    let registry = Arc::new(Registry::new());
    let mut harness = start_with(|options| {
        options.max_message = 1024;
        options.metrics = Some(Arc::clone(&registry) as Arc<dyn MetricsSink>);
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    assert_eq!(next_seq_or_disconnect(&mut harness.events).await, Some(1));
    // Too large even for the socket: the connection cannot go on.
    let huge = format!(
        r#"{{"t":"MESSAGE_CREATE","s":2,"op":0,"d":{{"content":"{}"}}}}"#,
        "a".repeat(4000)
    );
    send(&mut server, Message::text(huge)).await;
    assert_eq!(next_seq_or_disconnect(&mut harness.events).await, None);

    // A resume would replay the same message; the shard identifies.
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive_skipping_heartbeats(&mut server).await;
    assert!(identify.contains(r#""op":2"#), "{identify}");
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"def","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    send(
        &mut server,
        Message::text(r#"{"t":"TYPING_START","s":2,"op":0,"d":{}}"#),
    )
    .await;
    assert_eq!(next_seq_or_disconnect(&mut harness.events).await, Some(1));
    assert_eq!(next_seq_or_disconnect(&mut harness.events).await, Some(2));
    assert_eq!(
        registry.value(metrics::GATEWAY_OVERSIZED_TOTAL, &["unknown"]),
        Some(1.0)
    );
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
}

/// With compression the limit applies to the decompressed message.
#[cfg(feature = "compress-zlib")]
#[tokio::test]
async fn an_oversized_compressed_dispatch_is_counted_and_later_ones_still_arrive() {
    use std::io::Write as _;

    use rda_base::metrics::{self, MetricsSink, Registry};

    let registry = Arc::new(Registry::new());
    let mut harness = start_with(|options| {
        options.compression = Some(rda_gateway::shard::compress::Scheme::Zlib);
        options.max_message = 1024;
        options.metrics = Some(Arc::clone(&registry) as Arc<dyn MetricsSink>);
    })
    .await;
    let mut server = accept(&harness.listener).await;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let mut compressed = |text: &str| {
        encoder.write_all(text.as_bytes()).unwrap();
        encoder.flush().unwrap();
        Message::binary(std::mem::take(encoder.get_mut()))
    };
    send(&mut server, compressed(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, compressed(ready)).await;
    let big = format!(
        r#"{{"t":"MESSAGE_CREATE","s":2,"op":0,"d":{{"content":"{}"}}}}"#,
        "a".repeat(4000)
    );
    send(&mut server, compressed(&big)).await;
    let after = r#"{"t":"TYPING_START","s":3,"op":0,"d":{}}"#;
    send(&mut server, compressed(after)).await;
    let mut seqs = Vec::new();
    while seqs.last() != Some(&3) {
        match timeout(LIMIT, harness.events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            ShardEvent::Dispatch { seq: Some(seq), .. } => seqs.push(seq.seq()),
            ShardEvent::Disconnected { .. } => panic!("the shard reconnected"),
            _ => {}
        }
    }
    assert_eq!(seqs, [1, 3], "the oversized dispatch was dropped");
    assert_eq!(
        registry.value(metrics::GATEWAY_OVERSIZED_TOTAL, &["MESSAGE_CREATE"]),
        Some(1.0),
        "its event name was read while it was decompressed"
    );
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
}

/// A compressed message is never kept whole, but its guild is still read.
#[cfg(feature = "compress-zlib")]
#[tokio::test]
async fn a_dropped_compressed_guild_create_reports_its_guild() {
    use std::io::Write as _;

    use rda_gateway::shard::task::OversizedMessage;
    use rda_model::gateway::EventKind;
    use rda_model::id::GuildId;

    let mut harness = start_with(|options| {
        options.compression = Some(rda_gateway::shard::compress::Scheme::Zlib);
        options.max_message = 1024;
    })
    .await;
    let mut server = accept(&harness.listener).await;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let mut compressed = |text: &str| {
        encoder.write_all(text.as_bytes()).unwrap();
        encoder.flush().unwrap();
        Message::binary(std::mem::take(encoder.get_mut()))
    };
    send(&mut server, compressed(HELLO)).await;
    receive(&mut server).await;
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, compressed(ready)).await;
    // The guild's ID comes after channels with IDs of their own, far past
    // the limit.
    let channels = (0..200)
        .map(|n| format!(r#"{{"id":"{}","name":"channel-{n}"}}"#, 1000 + n))
        .collect::<Vec<_>>()
        .join(",");
    let big = format!(
        r#"{{"t":"GUILD_CREATE","s":2,"op":0,"d":{{"channels":[{channels}],"id":"41771983423143937"}}}}"#
    );
    let size = big.len();
    send(&mut server, compressed(&big)).await;
    let dropped = loop {
        match timeout(LIMIT, harness.events.recv())
            .await
            .unwrap()
            .unwrap()
        {
            ShardEvent::Oversized(dropped) => break dropped,
            ShardEvent::Dispatch { .. } => {}
            other => panic!("unexpected {other:?}"),
        }
    };
    let OversizedMessage {
        event,
        guild_id,
        bytes,
        ..
    } = dropped;
    assert_eq!(event, Some(EventKind::GuildCreate));
    assert_eq!(guild_id, GuildId::new(41_771_983_423_143_937));
    assert_eq!(bytes, size);
    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
}

/// The next event, which must come in time.
async fn next(events: &mut mpsc::Receiver<ShardEvent>) -> ShardEvent {
    timeout(LIMIT, events.recv()).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_session_discord_refuses_is_announced_after_the_disconnect() {
    let mut harness = start().await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    receive(&mut server).await;
    let url = harness.listener.local_addr().unwrap();
    let ready = format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"abc","resume_gateway_url":"ws://{url}","guilds":[]}}}}"#
    );
    send(&mut server, Message::text(ready)).await;
    assert!(matches!(
        next(&mut harness.events).await,
        ShardEvent::Dispatch { .. }
    ));

    // The first loss keeps the session, so nothing but the loss is told.
    send(&mut server, Message::text(r#"{"op":9,"d":true}"#)).await;
    assert!(matches!(
        next(&mut harness.events).await,
        ShardEvent::Disconnected { .. }
    ));
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive_skipping_heartbeats(&mut server).await;
    assert!(resume.contains(r#""op":6"#), "{resume}");

    // The resume is refused.
    send(&mut server, Message::text(r#"{"op":9,"d":false}"#)).await;
    assert!(matches!(
        next(&mut harness.events).await,
        ShardEvent::Disconnected { .. }
    ));
    let event = next(&mut harness.events).await;
    assert!(matches!(event, ShardEvent::SessionInvalidated), "{event:?}");

    // Refused again before the new session is ready: there is none to lose.
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive_skipping_heartbeats(&mut server).await;
    assert!(identify.contains(r#""op":2"#), "{identify}");
    send(&mut server, Message::text(r#"{"op":9,"d":false}"#)).await;
    assert!(matches!(
        next(&mut harness.events).await,
        ShardEvent::Disconnected { .. }
    ));
    let early = timeout(Duration::from_millis(200), harness.events.recv()).await;
    assert!(early.is_err(), "{early:?}");
    harness.cancel.cancel();
}

#[tokio::test]
async fn a_stored_session_marks_the_events_received_before_as_replays() {
    let mut harness = start_with(|options| {
        let mut stored = rda_gateway::persist::StoredSession::new("abc", None, 3, 1);
        stored.received_seq = 4;
        options.resume = Some(stored);
    })
    .await;
    let mut server = accept(&harness.listener).await;
    send(&mut server, Message::text(HELLO)).await;
    let resume = receive(&mut server).await;
    assert!(
        resume.contains(r#""op":6"#) && resume.contains(r#""seq":3"#),
        "{resume}"
    );
    for seq in 4..=5 {
        let event = format!(r#"{{"op":0,"s":{seq},"t":"X","d":{{}}}}"#);
        send(&mut server, Message::text(event)).await;
    }
    let mut seen = Vec::new();
    for _ in 0..2 {
        let ShardEvent::Dispatch { seq: Some(seq), .. } = next(&mut harness.events).await else {
            panic!("expected a dispatch");
        };
        seen.push(seq);
    }
    assert!(seen[0].is_replay());
    assert!(
        !seen[1].is_replay(),
        "5 arrived while no process was running"
    );
    assert!(seen[0].session().is_some());
    assert_eq!(seen[0].session(), seen[1].session());
    harness.cancel.cancel();
}

#[tokio::test]
async fn the_shard_tells_how_many_commands_it_can_still_send() {
    use rda_gateway::shard::control;
    use rda_gateway::shard::outbound::GatewayCommandError;

    let (handle, shard_control) = control::channel();
    let mut harness = start_with(|options| {
        options.control = Some(shard_control);
        options.session.library_name = "my-library".to_owned();
    })
    .await;
    let mut server = accept(&harness.listener).await;
    assert_eq!(
        handle.commands_left().await,
        Err(GatewayCommandError::SessionInactive)
    );
    send(&mut server, Message::text(HELLO)).await;
    let identify = receive(&mut server).await;
    let identify: serde_json::Value = serde_json::from_str(&identify).unwrap();
    let properties = &identify["d"]["properties"];
    assert_eq!(
        (&properties["browser"], &properties["device"]),
        (&"my-library".into(), &"my-library".into())
    );
    let ready = r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"abc","resume_gateway_url":"","guilds":[]}}"#;
    send(&mut server, Message::text(ready)).await;
    timeout(LIMIT, harness.events.recv())
        .await
        .unwrap()
        .unwrap();

    let before = handle.commands_left().await.unwrap();
    handle
        .send_raw(31, &serde_json::json!({ "guild_ids": ["1"] }))
        .await
        .unwrap();
    let sent = receive_skipping_heartbeats(&mut server).await;
    let sent: serde_json::Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(sent["op"], 31);
    assert_eq!(sent["d"]["guild_ids"][0], "1");
    // A heartbeat may have gone out in between.
    let after = handle.commands_left().await.unwrap();
    assert!((before - 2..before).contains(&after), "{before} {after}");
    assert!(before <= 114, "the reserve is not counted: {before}");

    harness.cancel.cancel();
    timeout(LIMIT, harness.shard).await.unwrap().unwrap();
    assert_eq!(
        handle.commands_left().await,
        Err(GatewayCommandError::ShardStopped)
    );
}
