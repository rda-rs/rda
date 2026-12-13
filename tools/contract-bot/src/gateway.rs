//! The gateway side: an RDA client connected for the whole run, with
//! streams of the events the checks wait for.

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::event::{EventParseError, EventStream, GuildCreate, MessageCreate, Ready, UnknownEvent};
use rda_base::time::{Clock, Mono};
use rda_http::client::Http;
use rda_model::gateway::Intents;
use rda_model::id::{GuildId, MessageId};
use rda_model::secret::Token;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::drift::{Drift, DriftKind, scan};

/// How long a check waits for a gateway event.
pub const EVENT_WAIT: Duration = Duration::from_secs(30);

/// How long stopping the client may take.
const STOP_WAIT: Duration = Duration::from_secs(15);

/// A running client and the streams the checks read.
pub struct Session {
    client: Client,
    clock: Arc<dyn Clock>,
    running: Option<JoinHandle<rda::Result>>,
    stop_reason: Option<String>,
    stop: Option<oneshot::Sender<()>>,
    ready: EventStream<Ready>,
    guilds: EventStream<GuildCreate>,
    messages: EventStream<MessageCreate>,
    /// Known dispatches that failed to parse.
    parse_failures: EventStream<EventParseError>,
    /// Names of unknown dispatches, from a handler: event streams only
    /// carry known events.
    unknown: tokio::sync::mpsc::UnboundedReceiver<String>,
    /// Whether a `READY` arrived.
    pub ready_seen: bool,
    /// Whether the test guild's `GUILD_CREATE` arrived.
    pub guild_seen: bool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("ready_seen", &self.ready_seen)
            .field("guild_seen", &self.guild_seen)
            .finish_non_exhaustive()
    }
}

/// What a wait found: the drift of the events it read, and whether the
/// awaited one came.
#[derive(Debug, Default)]
pub struct Waited {
    /// Whether the awaited event arrived.
    pub found: bool,
    /// Drift in every event read while waiting.
    pub drift: Vec<Drift>,
}

impl Session {
    /// Starts a client with `token` that serves over `http` (the
    /// recording client), with the intents the checks need.
    ///
    /// # Errors
    ///
    /// A message when the client setup is rejected.
    pub fn start(token: Token, http: Http, clock: Arc<dyn Clock>) -> Result<Self, String> {
        // discord: developers/events/gateway.mdx, "List of Intents":
        // GUILDS brings GUILD_CREATE, GUILD_MESSAGES brings MESSAGE_CREATE.
        let (unknown_sender, unknown) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::builder(token)
            .intents(Intents::GUILDS | Intents::GUILD_MESSAGES)
            .on(move |event: UnknownEvent| {
                let _ = unknown_sender.send(event.name().to_owned());
                async { Ok(()) }
            })
            .listen::<MessageCreate>()
            .include_own_messages()
            .build()
            .map_err(|error| format!("the client setup was rejected: {error}"))?;
        let ready = client.events::<Ready>();
        let guilds = client.events::<GuildCreate>();
        let messages = client.events::<MessageCreate>();
        let parse_failures = client.events::<EventParseError>();
        let (stop, stopped) = oneshot::channel::<()>();
        // The client runs over the recording HTTP client, so its own
        // requests go through the recorder too.
        let running = tokio::spawn({
            let client = client.clone();
            async move {
                client
                    .run_with_http(http, async {
                        let _ = stopped.await;
                    })
                    .await
            }
        });
        Ok(Self {
            client,
            clock,
            running: Some(running),
            stop_reason: None,
            stop: Some(stop),
            ready,
            guilds,
            messages,
            parse_failures,
            unknown,
            ready_seen: false,
            guild_seen: false,
        })
    }

    /// Why the client stopped, if it stopped on its own. Once it has
    /// stopped, every later call returns the same reason.
    pub async fn stopped(&mut self) -> Option<String> {
        if self.stop_reason.is_none()
            && let Some(running) = self.running.as_mut()
            && running.is_finished()
        {
            let result = running.await;
            self.running = None;
            self.stop_reason = Some(match result {
                Ok(Ok(())) => "the client stopped".to_owned(),
                Ok(Err(error)) => format!("the client stopped: {error}"),
                Err(error) => format!("the client task failed: {error}"),
            });
        }
        self.stop_reason.clone()
    }

    /// Waits up to `wait` for `READY`.
    pub async fn wait_ready(&mut self, wait: Duration) -> Waited {
        let mut waited = Waited::default();
        let deadline = self.clock.mono().saturating_add(wait);
        if let Some(ready) = next_before(&*self.clock, deadline, &mut self.ready).await {
            waited.drift.extend(scan("READY", ready.payload()));
            waited.found = true;
            self.ready_seen = true;
        }
        waited
    }

    /// Waits up to `wait` for the `GUILD_CREATE` of `guild`.
    pub async fn wait_guild(&mut self, guild: GuildId, wait: Duration) -> Waited {
        let mut waited = Waited::default();
        let deadline = self.clock.mono().saturating_add(wait);
        while let Some(event) = next_before(&*self.clock, deadline, &mut self.guilds).await {
            if event.id() == guild {
                waited.drift.extend(scan("GUILD_CREATE", event.payload()));
                waited.found = true;
                self.guild_seen = true;
                break;
            }
        }
        waited
    }

    /// Waits up to `wait` for the `MESSAGE_CREATE` of `message`.
    pub async fn wait_message(&mut self, message: MessageId, wait: Duration) -> Waited {
        let mut waited = Waited::default();
        let deadline = self.clock.mono().saturating_add(wait);
        while let Some(event) = next_before(&*self.clock, deadline, &mut self.messages).await {
            if event.payload().id == message {
                waited.drift.extend(scan("MESSAGE_CREATE", event.payload()));
                waited.found = true;
                break;
            }
        }
        waited
    }

    /// Takes what is queued without waiting: later `READY`s (a new
    /// session), more `GUILD_CREATE`s, other messages, unknown events and
    /// events that failed to parse, returning the drift in them.
    pub fn drain(&mut self) -> Vec<Drift> {
        let mut drift = Vec::new();
        while let Some(ready) = poll_now(self.ready.next()).flatten() {
            drift.extend(scan("READY", ready.payload()));
        }
        while let Some(guild) = poll_now(self.guilds.next()).flatten() {
            drift.extend(scan("GUILD_CREATE", guild.payload()));
        }
        while let Some(message) = poll_now(self.messages.next()).flatten() {
            drift.extend(scan("MESSAGE_CREATE", message.payload()));
        }
        while let Some(failed) = poll_now(self.parse_failures.next()).flatten() {
            drift.push(Drift {
                kind: DriftKind::ParseFailure,
                source: "gateway".to_owned(),
                type_name: String::new(),
                path: String::new(),
                name: failed.name().to_owned(),
                detail: failed.error().to_owned(),
            });
        }
        while let Ok(name) = self.unknown.try_recv() {
            drift.push(Drift {
                kind: DriftKind::UnknownEvent,
                source: "gateway".to_owned(),
                type_name: String::new(),
                path: String::new(),
                name,
                detail: String::new(),
            });
        }
        drift
    }

    /// Stops the client and waits for it to close.
    ///
    /// # Errors
    ///
    /// A message when the client failed or did not stop in time.
    pub async fn stop(mut self) -> Result<(), String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.client.shutdown();
        let Some(running) = self.running.take() else {
            return Ok(());
        };
        tokio::select! {
            result = running => match result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(format!("the client stopped with an error: {error}")),
                Err(error) => Err(format!("the client task failed: {error}")),
            },
            () = self.clock.sleep(STOP_WAIT) => Err("the client did not stop in time".to_owned()),
        }
    }
}

/// The next event of `stream`, or `None` at `deadline` or when the client
/// stopped.
async fn next_before<E>(
    clock: &dyn Clock,
    deadline: Mono,
    stream: &mut EventStream<E>,
) -> Option<E> {
    tokio::select! {
        event = stream.next() => event,
        () = clock.sleep_until(deadline) => None,
    }
}

/// Polls `future` once: its output if it is ready now, `None` otherwise.
fn poll_now<F: Future>(future: F) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(output) => Some(output),
        std::task::Poll::Pending => None,
    }
}
