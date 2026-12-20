//! Wake-up signals for workers through Redis pub/sub.
//!
//! The enqueue and dead-job retry scripts `PUBLISH` the queue's name on
//! the channel `<prefix>queues` when they add a job. A store that hands
//! out a [`QueueListener`] starts one task with a pub/sub connection of
//! its own that subscribes to that channel and turns messages into
//! [`QueueSignals`]. When the connection is lost, the task reconnects with
//! backoff; workers fall back to polling meanwhile, and are woken once
//! when it subscribes again, for the messages they missed.
//!
//! On a Redis Cluster a message published on any node reaches the
//! subscribers of every node, so the task subscribes on one seed node and
//! moves on to the next when that one fails.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use futures_core::Stream;
use rda_base::time::Clock;
use rda_store::queue::{QueueListener, QueueSignals};
use tokio::sync::oneshot;

/// The longest wait between two connection attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How long connecting and subscribing may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The listening side of a store: its signals and the task that feeds
/// them, started by the first [`listen`](Signals::listen). The task stops
/// when this is dropped, with the last clone of the store.
pub(crate) struct Signals {
    signals: QueueSignals,
    /// Dropped to stop the task; `None` until it was started.
    stop: Mutex<Option<oneshot::Sender<()>>>,
}

impl Signals {
    pub(crate) fn new() -> Self {
        Self {
            signals: QueueSignals::new(),
            stop: Mutex::new(None),
        }
    }

    /// A listener for `queue`, starting the subscribing task if it is not
    /// running yet; `None` outside a tokio runtime (workers then poll).
    pub(crate) fn listen(
        &self,
        queue: &str,
        clients: &[redis::Client],
        channel: String,
        clock: Arc<dyn Clock>,
    ) -> Option<QueueListener> {
        let mut stop = self.stop.lock().unwrap_or_else(PoisonError::into_inner);
        if stop.is_none() {
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let (sender, receiver) = oneshot::channel();
            let task = Task {
                clients: clients.to_vec(),
                channel,
                signals: self.signals.clone(),
                clock,
            };
            drop(runtime.spawn(task.run(receiver)));
            *stop = Some(sender);
        }
        Some(self.signals.listen(queue))
    }
}

/// The subscribing task.
struct Task {
    /// The servers to subscribe on, tried in turn; never empty.
    clients: Vec<redis::Client>,
    channel: String,
    signals: QueueSignals,
    clock: Arc<dyn Clock>,
}

impl Task {
    async fn run(self, mut stop: oneshot::Receiver<()>) {
        let mut failures = 0u32;
        let mut attempt = 0usize;
        loop {
            let Some(client) = self.clients.get(attempt % self.clients.len().max(1)) else {
                return;
            };
            attempt = attempt.wrapping_add(1);
            let session = self.session(client, &mut failures);
            let Some(reason) = until_stopped(&mut stop, session).await else {
                return;
            };
            let wait = Duration::from_secs(1)
                .saturating_mul(1 << failures.min(5))
                .min(MAX_BACKOFF);
            failures = failures.saturating_add(1);
            tracing::warn!(
                %reason,
                retry_in = ?wait,
                "redis: the connection that listens for new jobs failed; job workers poll until \
                 it is back"
            );
            if until_stopped(&mut stop, self.clock.sleep(wait))
                .await
                .is_none()
            {
                return;
            }
        }
    }

    /// Connects, subscribes and forwards messages until the connection
    /// fails, and returns why it failed. Resets `failures` once it is
    /// subscribed.
    async fn session(&self, client: &redis::Client, failures: &mut u32) -> String {
        let connect = async {
            let mut pubsub = client.get_async_pubsub().await?;
            pubsub.subscribe(&self.channel).await?;
            Ok::<_, redis::RedisError>(pubsub)
        };
        let deadline = self.clock.sleep(CONNECT_TIMEOUT);
        let mut connect = pin!(connect);
        let mut deadline = pin!(deadline);
        let connected = poll_fn(|cx| {
            if let Poll::Ready(result) = connect.as_mut().poll(cx) {
                return Poll::Ready(Some(result));
            }
            deadline.as_mut().poll(cx).map(|()| None)
        })
        .await;
        let pubsub = match connected {
            Some(Ok(pubsub)) => pubsub,
            Some(Err(error)) => return error.to_string(),
            None => return "connecting timed out".into(),
        };
        *failures = 0;
        // Jobs added before the subscription (at start, or while it was
        // down) sent messages nobody received.
        self.signals.notify_all();
        let mut messages = pubsub.into_on_message();
        loop {
            let next = poll_fn(|cx| Pin::new(&mut messages).poll_next(cx)).await;
            let Some(message) = next else {
                return "the server closed the connection".into();
            };
            if message.get_channel_name() == self.channel
                && let Ok(queue) = std::str::from_utf8(message.get_payload_bytes())
            {
                self.signals.notify(queue);
            }
        }
    }
}

/// Runs `future` until it completes, or returns `None` once `stop` fires
/// (or its sender is dropped).
async fn until_stopped<F: Future>(
    stop: &mut oneshot::Receiver<()>,
    future: F,
) -> Option<F::Output> {
    let mut future = pin!(future);
    poll_fn(|cx| {
        if Pin::new(&mut *stop).poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        future.as_mut().poll(cx).map(Some)
    })
    .await
}
