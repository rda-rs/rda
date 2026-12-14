//! Wake-up signals for workers through `LISTEN`/`NOTIFY`.
//!
//! The schema's triggers send a notification on [`CHANNEL`] when a job is
//! added or released to run earlier (migration 4). A store that hands out
//! a [`QueueListener`] starts one task that keeps a connection of its own
//! (a session: `LISTEN` does not survive a transaction-mode pooler) and
//! turns those notifications into [`QueueSignals`]. When the connection is
//! lost, the task reconnects with backoff; workers fall back to polling
//! meanwhile, and are woken once when it listens again, for the
//! notifications they missed.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use rda_base::time::Clock;
use rda_store::queue::{QueueListener, QueueSignals};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use tokio_postgres::{AsyncMessage, Client, Config, Connection};

use crate::describe;
use crate::pool::Tls;

/// The channel the schema's triggers notify.
const CHANNEL: &str = "rda_queues";

/// The longest wait between two connection attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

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

    /// A listener for `queue`, starting the listening task if it is not
    /// running yet; `None` outside a tokio runtime (workers then poll).
    pub(crate) fn listen(
        &self,
        queue: &str,
        config: &Config,
        tls: &Tls,
        schema: &str,
        clock: Arc<dyn Clock>,
    ) -> Option<QueueListener> {
        let mut stop = self.stop.lock().unwrap_or_else(PoisonError::into_inner);
        if stop.is_none() {
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let (sender, receiver) = oneshot::channel();
            let mut config = config.clone();
            // Notice a dead server on an idle connection within a minute
            // or so, rather than the system default of two hours.
            config
                .keepalives(true)
                .keepalives_idle(Duration::from_secs(30))
                .keepalives_interval(Duration::from_secs(10))
                .keepalives_retries(3);
            let task = Task {
                config,
                tls: tls.clone(),
                prefix: format!("{schema}:"),
                signals: self.signals.clone(),
                clock,
            };
            drop(runtime.spawn(task.run(receiver)));
            *stop = Some(sender);
        }
        Some(self.signals.listen(queue))
    }
}

/// The listening task.
struct Task {
    config: Config,
    tls: Tls,
    /// `<schema>:`, the start of the payloads meant for this store.
    prefix: String,
    signals: QueueSignals,
    clock: Arc<dyn Clock>,
}

impl Task {
    async fn run(self, mut stop: oneshot::Receiver<()>) {
        let mut failures = 0u32;
        loop {
            let session = self.session(&mut failures);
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
                "postgres: the connection that listens for new jobs failed; job workers poll \
                 until it is back"
            );
            if until_stopped(&mut stop, self.clock.sleep(wait))
                .await
                .is_none()
            {
                return;
            }
        }
    }

    /// Connects, listens and forwards notifications until the connection
    /// fails, and returns why it failed. Resets `failures` once it
    /// listens.
    async fn session(&self, failures: &mut u32) -> String {
        match self.tls.clone() {
            Tls::None => match self.config.connect(tokio_postgres::NoTls).await {
                Ok((client, connection)) => self.serve(client, connection, failures).await,
                Err(error) => describe(&error),
            },
            #[cfg(feature = "tls")]
            Tls::Rustls(make) => match self.config.connect(make).await {
                Ok((client, connection)) => self.serve(client, connection, failures).await,
                Err(error) => describe(&error),
            },
        }
    }

    /// Drives `connection`: sends `LISTEN`, then forwards notifications.
    async fn serve<S, T>(
        &self,
        client: Client,
        mut connection: Connection<S, T>,
        failures: &mut u32,
    ) -> String
    where
        S: AsyncRead + AsyncWrite + Unpin,
        T: AsyncRead + AsyncWrite + Unpin,
    {
        let statement = format!("LISTEN {CHANNEL}");
        let mut listening = Some(Box::pin(client.batch_execute(&statement)));
        poll_fn(|cx| {
            // The connection must be driven for `LISTEN` to be sent, so
            // both are polled here.
            loop {
                match connection.poll_message(cx) {
                    Poll::Ready(Some(Ok(AsyncMessage::Notification(note)))) => {
                        if note.channel() == CHANNEL {
                            self.forward(note.payload());
                        }
                    }
                    Poll::Ready(Some(Ok(_))) => {}
                    Poll::Ready(Some(Err(error))) => {
                        return Poll::Ready(describe(&error));
                    }
                    Poll::Ready(None) => {
                        return Poll::Ready("the server closed the connection".into());
                    }
                    Poll::Pending => break,
                }
            }
            if let Some(statement) = &mut listening
                && let Poll::Ready(result) = statement.as_mut().poll(cx)
            {
                listening = None;
                if let Err(error) = result {
                    return Poll::Ready(describe(&error));
                }
                *failures = 0;
                // Jobs added before this connection listened (at start,
                // or while it was down) sent signals nobody received.
                self.signals.notify_all();
            }
            Poll::Pending
        })
        .await
    }

    /// Signals the queue named in a notification's `payload`.
    fn forward(&self, payload: &str) {
        if let Some(queue) = payload.strip_prefix(&self.prefix) {
            self.signals.notify(queue);
        } else if payload.len() + 1 == self.prefix.len() && self.prefix.starts_with(payload) {
            // A queue name too long for the payload: wake every queue.
            self.signals.notify_all();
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
        if std::pin::Pin::new(&mut *stop).poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        future.as_mut().poll(cx).map(Some)
    })
    .await
}
