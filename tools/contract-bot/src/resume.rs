//! The resume check: a bot that is stopped and started again resumes its
//! gateway session from the record it saved at shutdown, instead of
//! starting a new one.
//!
//! The check runs two clients one after the other, each with session
//! persistence on and the same store file, the way two processes of one
//! bot would during a deploy:
//!
//! 1. The first client connects (`READY`), handles a message the check
//!    sends, and stops gracefully. It saves the session record: the
//!    session ID, the resume URL and the watermark, the last sequence
//!    number whose handlers finished.
//! 2. While no client runs, the check sends a second message.
//! 3. The second client opens the store file again and must resume:
//!    Discord replays the second message and ends the replay with
//!    `RESUMED`; a `READY` means a new session. The second message must
//!    reach the handlers exactly once, and the first one (at or below the
//!    watermark) not again.
//!
//! It costs one extra session start (IDENTIFY) and one resume, so a run
//! does it once, not on every canary walk.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::event::{AnyEvent, MessageCreate};
use rda::ext::{ChannelIdExt, MessageExt};
use rda::persist::Persistence;
use rda::store::Store;
use rda_base::time::{Clock, Mono};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::gateway::{EventKind, Intents};
use rda_model::id::MessageId;
use rda_model::message::Message;
use rda_model::secret::Token;
use rda_store::session::{SessionRecord, SessionStore};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::checks::Target;
use crate::drift::Drift;

/// The name of the check in the report.
pub const CHECK_NAME: &str = "gateway.resume";

/// How long stopping a client may take; the shutdown waits for the
/// handlers and writes the session record.
const STOP_WAIT: Duration = Duration::from_secs(15);

/// What the resume check needs besides the walker's REST client.
#[derive(Clone)]
pub struct ResumeCheck {
    /// The bot token both clients connect with.
    pub token: Token,
    /// A directory for the store file; created by the check and removed
    /// again after it.
    pub dir: PathBuf,
}

impl std::fmt::Debug for ResumeCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResumeCheck")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// Runs the check in `target`'s channel, sending with `http` and waiting
/// up to `wait` for each gateway step. The messages it sent and its store
/// file are removed afterwards, whether it passed or not.
///
/// # Errors
///
/// A message saying which step failed: no `READY`, no saved record, a new
/// session instead of a resume (with the likely causes), a replayed event
/// missing or handled twice.
pub async fn run(
    check: &ResumeCheck,
    http: &Http,
    clock: &dyn Clock,
    target: Target,
    wait: Duration,
) -> Result<((), Vec<Drift>), String> {
    let _ = std::fs::remove_dir_all(&check.dir);
    std::fs::create_dir_all(&check.dir).map_err(|error| {
        format!(
            "the store directory {} cannot be created: {error}",
            check.dir.display()
        )
    })?;
    let mut sent = Vec::new();
    let result = steps(check, http, clock, target, wait, &mut sent).await;
    for message in &sent {
        let _ = message.delete(http).await;
    }
    let _ = std::fs::remove_dir_all(&check.dir);
    result.map(|()| ((), Vec::new()))
}

async fn steps(
    check: &ResumeCheck,
    http: &Http,
    clock: &dyn Clock,
    target: Target,
    wait: Duration,
    sent: &mut Vec<Message>,
) -> Result<(), String> {
    let path = check.dir.join("sessions.redb");

    // The first process: a new session, one handled message, a graceful stop.
    let mut first = Process::start(&check.token, open(&path)?, http.clone())?;
    match first.next_start(clock, wait).await {
        Some(EventKind::Ready) => {}
        Some(_) => return Err("the first client resumed although its store was empty".into()),
        None => return Err(first.no_start("READY", wait, clock).await),
    }
    let before = send(http, target, "before the restart", sent).await?;
    if !first.handled(before, clock, wait).await {
        return Err(format!(
            "the first client did not handle its message within {} s",
            wait.as_secs()
        ));
    }
    first.stop(clock).await?;

    // The record the first process left, read like the next process does.
    let store = open(&path)?;
    let record = saved_record(&store, target).await?;

    // Sent while no client runs: Discord keeps it for the resumed session.
    let during = send(http, target, "while the bot was down", sent).await?;

    // The second process: same store file, must resume.
    let mut second = Process::start(&check.token, store, http.clone())?;
    match second.next_start(clock, wait).await {
        Some(EventKind::Resumed) => {}
        Some(_) => {
            return Err(format!(
                "the restarted client started a new session (READY) instead of resuming \
                 the saved one (watermark {}; sessions older than {} s are not resumed): \
                 either the client did not use the record or Discord answered the RESUME \
                 with INVALID_SESSION",
                record.watermark_seq,
                Persistence::new().max_session_age.as_secs()
            ));
        }
        None => return Err(second.no_start("RESUMED", wait, clock).await),
    }
    let replayed = second.handled(during, clock, wait).await;
    let (handled, starts) = second.stop(clock).await?;
    if !replayed {
        return Err(
            "the message sent while the bot was down was not replayed to the handlers".into(),
        );
    }
    if starts.contains(&EventKind::Ready) {
        return Err("the restarted client started a new session (READY) after resuming".into());
    }
    let count = |id: MessageId| handled.iter().filter(|&&seen| seen == id).count();
    if count(during) != 1 {
        return Err(format!(
            "the replayed message reached the handlers {} times",
            count(during)
        ));
    }
    if count(before) > 0 {
        return Err(format!(
            "a message at or below the watermark ({}) reached the handlers again after the resume",
            record.watermark_seq
        ));
    }
    Ok(())
}

/// Opens the store file at `path`, as a new process would.
fn open(path: &Path) -> Result<Store, String> {
    Store::local(path).map_err(|error| format!("the store file cannot be opened: {error}"))
}

/// Sends a marker message into the test channel and keeps it for cleanup.
async fn send(
    http: &Http,
    target: Target,
    when: &str,
    sent: &mut Vec<Message>,
) -> Result<MessageId, String> {
    let message = target
        .channel
        .send(
            http,
            Reply::new().content(format!("RDA contract check: resume, {when}")),
        )
        .await
        .map_err(|error| format!("the message {when} could not be sent: {error}"))?;
    let id = message.id;
    sent.push(message);
    Ok(id)
}

/// The session record saved for the shard of the test guild, checked for
/// what a resume needs.
async fn saved_record(store: &Store, target: Target) -> Result<SessionRecord, String> {
    let sessions = SessionStore::new(Arc::clone(store.kv()), Arc::clone(store.leases()));
    let load = async |shard: u32| {
        sessions
            .load(shard)
            .await
            .map_err(|error| format!("the saved session record is unreadable: {error}"))
    };
    let missing = || "no session record was saved at shutdown".to_owned();
    let mut record = load(0).await?.ok_or_else(missing)?;
    // discord: developers/events/gateway.mdx, "Sharding": a guild's shard
    // is (guild_id >> 22) % num_shards.
    let shard =
        u32::try_from((target.guild.get() >> 22) % u64::from(record.total.max(1))).unwrap_or(0);
    if shard != 0 {
        record = load(shard).await?.ok_or_else(missing)?;
    }
    if record.session_id.is_empty() || record.resume_url.is_empty() {
        return Err("the saved record lacks the session ID or the resume URL".into());
    }
    if record.watermark_seq == 0 || record.watermark_seq > record.received_seq {
        return Err(format!(
            "the saved watermark {} does not fit the last received sequence {}",
            record.watermark_seq, record.received_seq
        ));
    }
    Ok(record)
}

/// One client with session persistence, standing in for one process.
struct Process {
    client: Client,
    running: Option<JoinHandle<rda::Result>>,
    stop: Option<oneshot::Sender<()>>,
    /// `READY` and `RESUMED`, in the order the handlers got them.
    starts: mpsc::UnboundedReceiver<EventKind>,
    /// The IDs of the messages the handlers got.
    messages: mpsc::UnboundedReceiver<MessageId>,
    /// The IDs read from `messages` so far, in order.
    seen: Vec<MessageId>,
}

impl Process {
    fn start(token: &Token, store: Store, http: Http) -> Result<Self, String> {
        let (start_sender, starts) = mpsc::unbounded_channel();
        let (message_sender, messages) = mpsc::unbounded_channel();
        // Both clients ask for the same intents: a session is resumed only
        // with the intents it was opened with.
        let client = Client::builder(token.clone())
            .intents(Intents::GUILDS | Intents::GUILD_MESSAGES)
            .on(move |event: AnyEvent| {
                let kind = event.kind();
                if matches!(kind, EventKind::Ready | EventKind::Resumed) {
                    let _ = start_sender.send(kind);
                }
                async { Ok(()) }
            })
            .on(move |message: MessageCreate| {
                let _ = message_sender.send(message.id);
                async { Ok(()) }
            })
            .include_own_messages()
            .store(store)
            .persist_sessions(Persistence::new())
            .build()
            .map_err(|error| format!("the client setup was rejected: {error}"))?;
        let (stop, stopped) = oneshot::channel::<()>();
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
            running: Some(running),
            stop: Some(stop),
            starts,
            messages,
            seen: Vec::new(),
        })
    }

    /// The next `READY` or `RESUMED`, or `None` after `wait`.
    async fn next_start(&mut self, clock: &dyn Clock, wait: Duration) -> Option<EventKind> {
        let deadline = clock.mono().saturating_add(wait);
        tokio::select! {
            kind = self.starts.recv() => kind,
            () = clock.sleep_until(deadline) => None,
        }
    }

    /// Why no `event` arrived: the client's error if it stopped, else the
    /// timeout. Stops the client.
    async fn no_start(mut self, event: &str, wait: Duration, clock: &dyn Clock) -> String {
        if let Some(running) = self.running.take_if(|running| running.is_finished()) {
            return match running.await {
                Ok(Ok(())) => format!("the client stopped before {event}"),
                Ok(Err(error)) => format!("the client stopped before {event}: {error}"),
                Err(error) => format!("the client task failed: {error}"),
            };
        }
        let _ = self.stop(clock).await;
        format!("no {event} within {} s", wait.as_secs())
    }

    /// Whether the handlers got message `id` within `wait`. Every ID read
    /// is kept for [`stop`](Self::stop).
    async fn handled(&mut self, id: MessageId, clock: &dyn Clock, wait: Duration) -> bool {
        let deadline: Mono = clock.mono().saturating_add(wait);
        loop {
            tokio::select! {
                seen = self.messages.recv() => match seen {
                    Some(seen) => {
                        self.seen.push(seen);
                        if seen == id {
                            return true;
                        }
                    }
                    None => return false,
                },
                () = clock.sleep_until(deadline) => return false,
            }
        }
    }

    /// Stops the client gracefully, which saves its session, and returns
    /// the IDs of every message its handlers got, and the `READY`s and
    /// `RESUMED`s not read yet.
    ///
    /// # Errors
    ///
    /// A message when the client failed or did not stop in time.
    async fn stop(mut self, clock: &dyn Clock) -> Result<(Vec<MessageId>, Vec<EventKind>), String> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.client.shutdown();
        if let Some(running) = self.running.take() {
            tokio::select! {
                result = running => match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return Err(format!("the client stopped with an error: {error}")),
                    Err(error) => return Err(format!("the client task failed: {error}")),
                },
                () = clock.sleep(STOP_WAIT) => {
                    return Err("the client did not stop in time".into());
                }
            }
        }
        while let Ok(id) = self.messages.try_recv() {
            self.seen.push(id);
        }
        let mut starts = Vec::new();
        while let Ok(kind) = self.starts.try_recv() {
            starts.push(kind);
        }
        // The client and its store file are released when `self` drops.
        Ok((std::mem::take(&mut self.seen), starts))
    }
}
