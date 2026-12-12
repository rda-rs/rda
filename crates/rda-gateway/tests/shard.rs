//! The shard IO task against a local fake gateway.

use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use rda_base::time::Clock;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardEvent, ShardExit, ShardOptions};
use rda_model::gateway::Intents;
use rda_model::secret::Token;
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
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let token = Token::new("test-token").unwrap();
    let session = SessionConfig::new(
        token,
        ShardId {
            number: 0,
            total: 1,
        },
        Intents::GUILDS,
    );
    #[cfg_attr(
        not(any(feature = "compress-zlib", feature = "compress-zstd")),
        allow(unused_mut)
    )]
    let mut options = ShardOptions::new(session, url);
    #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
    {
        options.compression = None;
    }
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let queue: Arc<dyn IdentifyQueue> = Arc::new(MemoryIdentifyQueue::new(Arc::clone(&clock), 1));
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
    assert_eq!(event, ShardEvent::Dispatch(ready.into()));

    // Op 7: the shard closes and reconnects. Nothing listens on the resume
    // URL from READY, so the connect fails, the resume URL is dropped, and the
    // shard resumes against the base URL.
    send(&mut server, Message::text(r#"{"op":7,"d":null}"#)).await;
    let event = timeout(LIMIT, harness.events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event,
        ShardEvent::Disconnected {
            code: None,
            will_reconnect: true
        }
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
    assert_eq!(
        event,
        ShardEvent::Disconnected {
            code: Some(4004),
            will_reconnect: false
        }
    );
    let exit = timeout(LIMIT, harness.shard).await.unwrap().unwrap();
    assert_eq!(exit, ShardExit::Fatal(FatalReason::TokenInvalid));
}
