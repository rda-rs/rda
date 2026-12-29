//! [`FakeGateway`]: a local WebSocket server that plays the Discord gateway,
//! for testing shards, resumes and reconnects without a network.
//!
//! The test drives each connection by hand: send HELLO, read what the shard
//! sent, answer with READY and dispatches, ask for a reconnect, close with a
//! code. Heartbeats are acknowledged automatically, so a test only sees the
//! frames it cares about. When the shard connects with
//! `compress=zlib-stream`, everything sent to it is zlib-compressed the way
//! Discord does it (one stream per connection, a sync flush per message).
//!
//! Apart from a short limit on each WebSocket handshake (see
//! [`FakeGateway::accept`]), the fake has no timeouts of its own; wrap the
//! calls in your test's timeout.
//!
//! # Examples
//!
//! ```no_run
//! # async fn example() -> std::io::Result<()> {
//! use rda_test::gateway::FakeGateway;
//!
//! let gateway = FakeGateway::start().await?;
//! // Point the shard at gateway.url(), then:
//! let mut connection = gateway.accept().await?;
//! connection.hello(45_000).await?;
//! let identify = connection.expect_op(2).await?;
//! assert!(identify.contains("\"intents\""));
//! connection.ready("session", "ws://unused.invalid").await?;
//! connection.dispatch("MESSAGE_CREATE", r#"{"id":"1"}"#).await?;
//! # Ok(())
//! # }
//! ```

use std::future::poll_fn;
use std::io::{self, Write as _};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use flate2::write::ZlibEncoder;
use futures_core::Stream;
use futures_sink::Sink;
use rda_gateway::shard::peek::peek;
use tokio::net::{TcpListener, TcpStream};
use tokio_websockets::{CloseCode, Message, ServerBuilder, WebSocketStream};

/// How long [`FakeGateway::accept`] waits for one WebSocket handshake by
/// default. A local client sends its upgrade request right after
/// connecting; this only has to outlast a stalled test machine, and stays
/// below the shard's own connect timeout so its retry is not kept waiting.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// How many handshakes in a row [`FakeGateway::accept`] skips before it
/// returns the last failure.
pub const MAX_FAILED_HANDSHAKES: u32 = 3;

/// A fake Discord gateway listening on a local port.
#[derive(Debug)]
pub struct FakeGateway {
    listener: TcpListener,
    url: String,
    handshake_timeout: Duration,
    /// The last epoch handed out, shared with the connections.
    epochs: Arc<AtomicU64>,
}

impl FakeGateway {
    /// Starts listening on a free port of `127.0.0.1`.
    ///
    /// # Errors
    ///
    /// When no local port can be bound.
    pub async fn start() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ws://{}", listener.local_addr()?);
        Ok(Self {
            listener,
            url,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            epochs: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Sets how long [`accept`](Self::accept) waits for each WebSocket
    /// handshake ([`DEFAULT_HANDSHAKE_TIMEOUT`] unless changed). The time
    /// is tokio's: under paused time it passes as soon as the runtime is
    /// idle, so keep tests that accept connections on real time.
    #[must_use]
    pub fn handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// The URL to give the shard as its gateway URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Waits for the next shard connection and completes the WebSocket
    /// handshake.
    ///
    /// A connection whose handshake fails, or does not finish within the
    /// [handshake timeout](Self::handshake_timeout), is skipped (and logged
    /// at debug level) and the next one is awaited, as a real gateway
    /// would. This matters on a busy machine: a shard whose connect
    /// attempt timed out drops it mid-handshake, and that abandoned
    /// connection sits in the listener queue ahead of the shard's retry. A
    /// connection that never sends its request holds up the ones behind it
    /// only until the timeout.
    ///
    /// After [`MAX_FAILED_HANDSHAKES`] failures in a row the last one is
    /// returned, so a client that always sends a bad upgrade request fails
    /// the test with the reason instead of running into its timeout.
    ///
    /// # Errors
    ///
    /// When the listener itself fails to accept a connection, or after
    /// [`MAX_FAILED_HANDSHAKES`] failed handshakes in a row (with
    /// [`io::ErrorKind::TimedOut`] if the last one ran out of time).
    ///
    /// # Panics
    ///
    /// When the tokio runtime has no time driver (`#[tokio::test]` and
    /// `#[tokio::main]` enable it).
    pub async fn accept(&self) -> io::Result<Connection> {
        let mut failures = 0;
        let (request, socket) = loop {
            let (stream, peer) = self.listener.accept().await?;
            let builder = ServerBuilder::new();
            let handshake = builder.accept(stream);
            let error = match tokio::time::timeout(self.handshake_timeout, handshake).await {
                Ok(Ok(accepted)) => break accepted,
                Ok(Err(error)) => io::Error::other(error),
                Err(_) => io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("no WebSocket handshake within {:?}", self.handshake_timeout),
                ),
            };
            failures += 1;
            // Usually an attempt the client already gave up on; its retry
            // arrives on a new connection.
            tracing::debug!(%peer, %error, failures, "skipping a failed fake gateway handshake");
            if failures >= MAX_FAILED_HANDSHAKES {
                return Err(error);
            }
        };
        let query = request.uri().query().unwrap_or_default();
        let zlib = query.split('&').any(|pair| pair == "compress=zlib-stream");
        Ok(Connection {
            socket,
            zlib: zlib.then(|| ZlibEncoder::new(Vec::new(), flate2::Compression::default())),
            query: query.to_owned(),
            seq: 0,
            epoch: next_epoch(&self.epochs),
            epochs: Arc::clone(&self.epochs),
            shard: [0, 1],
        })
    }
}

/// One shard connection to the [`FakeGateway`].
pub struct Connection {
    socket: WebSocketStream<TcpStream>,
    zlib: Option<ZlibEncoder<Vec<u8>>>,
    query: String,
    seq: u64,
    epoch: u64,
    epochs: Arc<AtomicU64>,
    /// The shard number and count of the last IDENTIFY.
    shard: [u32; 2],
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("query", &self.query)
            .field("seq", &self.seq)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// What the shard did next.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Received {
    /// A gateway payload with opcode `op` (heartbeats excluded; those are
    /// acknowledged automatically).
    #[non_exhaustive]
    Payload {
        /// The opcode.
        op: u8,
        /// The whole JSON text.
        text: String,
    },
    /// The shard closed the connection with `code`, if it sent one.
    Closed(Option<u16>),
}

impl Connection {
    /// The query string the shard connected with (`v=10&encoding=json...`).
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether the shard asked for zlib-stream compression.
    pub fn is_compressed(&self) -> bool {
        self.zlib.is_some()
    }

    /// The sequence number of the last dispatch sent.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The connection's epoch: a number from `1` that grows with every
    /// connection this gateway accepts and with every
    /// [`ready`](Self::ready) sent, so it changes whenever the sequence
    /// numbers may start again. Positions `(epoch, seq)` of the dispatches
    /// sent through one gateway order the way they were sent on each
    /// shard; plain sequence numbers do not once a shard reconnects.
    ///
    /// A resumed session gets a new epoch too, as it comes on a new
    /// connection; its numbers continue (see [`set_seq`](Self::set_seq)),
    /// so its positions still order after the old ones.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Sets the sequence number the next dispatch follows, for example to
    /// continue a session on a resumed connection.
    pub fn set_seq(&mut self, seq: u64) {
        self.seq = seq;
    }

    /// Sends HELLO with a heartbeat interval of `interval_ms`.
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    pub async fn hello(&mut self, interval_ms: u64) -> io::Result<()> {
        self.send_raw(&format!(
            r#"{{"op":10,"s":null,"t":null,"d":{{"heartbeat_interval":{interval_ms}}}}}"#
        ))
        .await
    }

    /// Sends READY for `session_id` with `resume_url` as the resume gateway
    /// URL, as the first dispatch of a new session (sequence number 1).
    /// It starts a new [epoch](Self::epoch), and names the shard that the
    /// IDENTIFY read before was for (0 of 1 without one).
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    pub async fn ready(&mut self, session_id: &str, resume_url: &str) -> io::Result<u64> {
        let [shard, total] = self.shard;
        self.seq = 0;
        self.epoch = next_epoch(&self.epochs);
        let d = format!(
            r#"{{"v":10,"session_id":"{session_id}","resume_gateway_url":"{resume_url}","guilds":[],"user":{{"id":"1","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}},"shard":[{shard},{total}]}}"#
        );
        self.dispatch("READY", &d).await
    }

    /// Sends a dispatch `t` with payload `d` (JSON) and the next sequence
    /// number, which it returns.
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    pub async fn dispatch(&mut self, t: &str, d: &str) -> io::Result<u64> {
        self.seq += 1;
        let seq = self.seq;
        self.send_raw(&format!(r#"{{"op":0,"s":{seq},"t":"{t}","d":{d}}}"#))
            .await?;
        Ok(seq)
    }

    /// Asks the shard to reconnect (opcode 7).
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    pub async fn request_reconnect(&mut self) -> io::Result<()> {
        self.send_raw(r#"{"op":7,"s":null,"t":null,"d":null}"#)
            .await
    }

    /// Invalidates the session (opcode 9).
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    pub async fn invalid_session(&mut self, resumable: bool) -> io::Result<()> {
        self.send_raw(&format!(r#"{{"op":9,"s":null,"t":null,"d":{resumable}}}"#))
            .await
    }

    /// Closes the connection with `code` and `reason`.
    ///
    /// # Errors
    ///
    /// When the connection is gone or `code` is not a valid close code.
    pub async fn close(&mut self, code: u16, reason: &str) -> io::Result<()> {
        let code = CloseCode::try_from(code).map_err(io::Error::other)?;
        self.send(Message::close(Some(code), reason)).await
    }

    /// Sends a JSON text as one gateway message (compressed if the shard
    /// asked for it).
    ///
    /// # Errors
    ///
    /// When the connection is gone.
    pub async fn send_raw(&mut self, json: &str) -> io::Result<()> {
        let message = match &mut self.zlib {
            Some(zlib) => Message::binary(compress(zlib, json.as_bytes())?),
            None => Message::text(json.to_owned()),
        };
        self.send(message).await
    }

    /// The next thing the shard did, answering heartbeats along the way.
    ///
    /// # Errors
    ///
    /// When the connection fails, or the shard sent a frame that is not a
    /// gateway payload.
    pub async fn recv(&mut self) -> io::Result<Received> {
        loop {
            if let Some(received) = self.recv_any().await? {
                return Ok(received);
            }
        }
    }

    /// The next thing the shard did; `None` for a heartbeat, which is
    /// answered.
    pub(crate) async fn recv_any(&mut self) -> io::Result<Option<Received>> {
        loop {
            let message = poll_fn(|cx| Pin::new(&mut self.socket).poll_next(cx)).await;
            let message = match message {
                None => return Ok(Some(Received::Closed(None))),
                Some(message) => message.map_err(io::Error::other)?,
            };
            if let Some((code, _)) = message.as_close() {
                return Ok(Some(Received::Closed(Some(u16::from(code)))));
            }
            let Some(text) = message.as_text() else {
                continue;
            };
            let op = peek(text.as_bytes()).map_err(io::Error::other)?.op;
            if op == 1 {
                self.send_raw(r#"{"op":11,"s":null,"t":null,"d":null}"#)
                    .await?;
                return Ok(None);
            }
            // discord: developers/events/gateway-events.mdx, "Identify".
            if op == 2 {
                self.shard = identified_shard(text).unwrap_or([0, 1]);
            }
            return Ok(Some(Received::Payload {
                op,
                text: text.to_owned(),
            }));
        }
    }

    /// Reads the next payload the shard sends, which must have the opcode
    /// `op`, and returns its JSON text. Heartbeats are answered and skipped.
    ///
    /// # Errors
    ///
    /// When the connection fails or closes first, or the shard sends a
    /// different opcode.
    pub async fn expect_op(&mut self, op: u8) -> io::Result<String> {
        match self.recv().await? {
            Received::Payload { op: got, text } if got == op => Ok(text),
            other => Err(io::Error::other(format!(
                "expected opcode {op}, got {other:?}"
            ))),
        }
    }

    /// Reads until the shard closes the connection and returns its close
    /// code.
    ///
    /// # Errors
    ///
    /// When the connection fails.
    pub async fn expect_close(&mut self) -> io::Result<Option<u16>> {
        loop {
            if let Received::Closed(code) = self.recv().await? {
                return Ok(code);
            }
        }
    }

    async fn send(&mut self, message: Message) -> io::Result<()> {
        let socket = &mut self.socket;
        poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))
            .await
            .map_err(io::Error::other)?;
        Pin::new(&mut *socket)
            .start_send(message)
            .map_err(io::Error::other)?;
        poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx))
            .await
            .map_err(io::Error::other)
    }
}

/// The shard number and count in the IDENTIFY payload `text`.
fn identified_shard(text: &str) -> Option<[u32; 2]> {
    let payload: serde_json::Value = serde_json::from_str(text).ok()?;
    serde_json::from_value(payload["d"]["shard"].clone()).ok()
}

/// Hands out the next epoch of a gateway.
fn next_epoch(epochs: &AtomicU64) -> u64 {
    epochs.fetch_add(1, Ordering::Relaxed) + 1
}

/// Compresses one message on the connection's zlib stream, ending it with a
/// sync flush (`00 00 FF FF`) like Discord.
fn compress(zlib: &mut ZlibEncoder<Vec<u8>>, input: &[u8]) -> io::Result<Vec<u8>> {
    zlib.write_all(input)?;
    zlib.flush()?;
    Ok(std::mem::take(zlib.get_mut()))
}
