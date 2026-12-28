//! Gateway commands from workers: read from the shards' command streams
//! and sent on the shards.
//!
//! Each shard's commands go through its handle in order, so they count
//! against the shard's outgoing limit (120 per 60 seconds, with room kept
//! for heartbeats) like the proxy's own. Presences and voice states do not
//! wait behind the other commands, of which only [`WAITING`] may wait: a
//! worker gives up on an answer long before a longer line has moved. A member
//! request that names a
//! reply partition registers its nonce in [`Routes`], and the publisher
//! sends the request's chunks to that partition, where the requesting
//! worker reads them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::metrics::{MetricsSink as _, PROXY_GATEWAY_COMMANDS_TOTAL, Registry};
use rda_base::time::{Clock, Mono};
use rda_gateway::shard::control::ShardHandle;
use rda_gateway::source::command::{self, CommandKind, ShardCommand};
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::sync::mpsc;

use super::bus::{Bus, Reader};
use super::health::GatewayStats;
use super::presence::Presences;

/// How old a member request or voice state may be when its shard gets it;
/// older ones are dropped, as their sender stopped waiting. Presence updates
/// are always applied.
const MAX_AGE: Duration = Duration::from_secs(60);
/// How many commands may wait for a shard's outgoing limit; more are refused,
/// as a shard refuses those of its own process.
const WAITING: usize = 128;
/// How long a member request's nonce routes its chunks: the longest a
/// worker waits for the whole answer.
const ROUTE_TTL: Duration = Duration::from_secs(120);
/// The most nonces routed at once; the oldest is dropped beyond.
const MAX_ROUTES: usize = 4096;
/// How long to wait after Redis failed.
const RETRY: Duration = Duration::from_secs(1);

/// The outcomes counted in `rda_proxy_gateway_commands_total{outcome}`:
/// sent (the shard took it), failed (not connected, too many waiting,
/// ...), stale (a member request or voice state
/// that waited too long) and rejected (did not decode: wrong MAC, not a
/// command a shard may send).
const OUTCOMES: [&str; 4] = ["sent", "failed", "stale", "rejected"];

/// Counters of the command forwarding, in the proxy's registry.
#[derive(Debug)]
pub(crate) struct CommandStats {
    metrics: Arc<Registry>,
    /// The reader's rejected entries counted so far; the reader keeps a
    /// running total.
    rejected: AtomicU64,
}

impl CommandStats {
    /// Counters in `metrics`, every outcome starting at `0`.
    pub(crate) fn new(metrics: Arc<Registry>) -> Self {
        for outcome in OUTCOMES {
            metrics.add(PROXY_GATEWAY_COMMANDS_TOTAL, &[outcome], 0);
        }
        Self {
            metrics,
            rejected: AtomicU64::new(0),
        }
    }

    /// Counts one command with `outcome` (`sent`, `failed` or `stale`).
    pub(crate) fn count(&self, outcome: &'static str) {
        debug_assert!(OUTCOMES.contains(&outcome), "{outcome}");
        self.metrics
            .increment(PROXY_GATEWAY_COMMANDS_TOTAL, &[outcome]);
    }

    /// How many commands had `outcome`.
    #[cfg(test)]
    pub(crate) fn get(&self, outcome: &str) -> u64 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        self.metrics
            .value(PROXY_GATEWAY_COMMANDS_TOTAL, &[outcome])
            .map_or(0, |value| value as u64)
    }

    /// Brings the `rejected` count up to `total`, the reader's running
    /// total of entries that did not decode.
    pub(super) fn rejected(&self, total: u64) {
        let before = self.rejected.swap(total, Ordering::Relaxed);
        if total > before {
            self.metrics
                .add(PROXY_GATEWAY_COMMANDS_TOTAL, &["rejected"], total - before);
        }
    }
}

/// Where the chunks of member requests from workers go, by shard and
/// nonce.
#[derive(Debug, Default)]
pub(crate) struct Routes {
    routes: Mutex<HashMap<(u32, String), (u32, Mono)>>,
}

impl Routes {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(u32, String), (u32, Mono)>> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the chunks with `nonce` on `shard` to `partition` until
    /// `expires`.
    fn insert(&self, shard: u32, nonce: String, partition: u32, expires: Mono) {
        let mut routes = self.lock();
        if routes.len() >= MAX_ROUTES {
            let oldest = routes
                .iter()
                .min_by_key(|(_, (_, expires))| *expires)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                routes.remove(&oldest);
            }
        }
        routes.insert((shard, nonce), (partition, expires));
    }

    /// Whether no route is registered; the publisher then skips looking.
    pub(crate) fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// The partition for the reply with `nonce` on `shard`; `last` removes
    /// the route (the last chunk, or a rate limit that ends the request).
    pub(crate) fn route(&self, shard: u32, nonce: &str, last: bool, now: Mono) -> Option<u32> {
        let mut routes = self.lock();
        routes.retain(|_, (_, expires)| *expires > now);
        let key = (shard, nonce.to_owned());
        let partition = routes.get(&key).map(|(partition, _)| *partition);
        if last {
            routes.remove(&key);
        }
        partition
    }
}

/// The handles of the shards that serve, by shard number. A shard that was
/// started again gets a new one, which the commands that wait use too.
#[derive(Clone)]
pub(super) struct Handles(Arc<Mutex<Current>>);

struct Current {
    shards: HashMap<u32, ShardHandle>,
    /// The shards started again since [`Handles::take_replaced`].
    replaced: Vec<u32>,
}

impl Handles {
    pub(super) fn new(shards: HashMap<u32, ShardHandle>) -> Self {
        Self(Arc::new(Mutex::new(Current {
            shards,
            replaced: Vec::new(),
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Current> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Shard `shard` was started again, as `handle`.
    pub(super) fn replace(&self, shard: u32, handle: ShardHandle) {
        let mut current = self.lock();
        current.shards.insert(shard, handle);
        if !current.replaced.contains(&shard) {
            current.replaced.push(shard);
        }
    }

    fn get(&self, shard: u32) -> Option<ShardHandle> {
        self.lock().shards.get(&shard).cloned()
    }

    /// A shard started again that this was not told of yet.
    fn take_replaced(&self) -> Option<u32> {
        self.lock().replaced.pop()
    }
}

/// Where the commands come from.
pub(super) struct Sources {
    pub(super) reader: Reader,
    /// Sent before anything read.
    pub(super) first: Vec<ShardCommand>,
    pub(super) broker: Bus,
    /// The presences the shards identified with.
    pub(super) presences: Presences,
}

/// Reads the commands for the shards in `handles` and sends them, until
/// `cancel` fires.
pub(super) async fn run(
    sources: Sources,
    handles: Handles,
    routes: Arc<Routes>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    cancel: Cancellation,
) {
    let Sources {
        mut reader,
        mut first,
        broker,
        presences,
    } = sources;
    let tracker = TaskTracker::new();
    let mut lines: HashMap<u32, Lines> = HashMap::new();
    loop {
        // A shard that is back identified with the presence it had at first,
        // and did not take one that came while it was away.
        while let Some(shard) = handles.take_replaced() {
            match super::presence::missed(&broker, shard..shard + 1, &presences).await {
                Ok(missed) => first.extend(missed),
                Err(error) => tracing::warn!(
                    %error,
                    shard,
                    "cannot read the presence of a shard that is back; it keeps its first one"
                ),
            }
        }
        let read = if first.is_empty() {
            tokio::select! {
                () = cancel.cancelled() => break,
                read = reader.read() => read,
            }
        } else {
            Ok(std::mem::take(&mut first))
        };
        stats.commands.rejected(reader.rejected());
        let commands = match read {
            Ok(commands) => commands,
            Err(error) => {
                tracing::warn!(%error, "reading worker commands failed; retrying");
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = clock.sleep(RETRY) => continue,
                }
            }
        };
        let mut stale = 0_u32;
        for command in commands {
            if is_stale(&command, &*clock) {
                stats.commands.count("stale");
                stale += 1;
                continue;
            }
            if let (Some(partition), Some(nonce)) = (command.reply_partition, command.nonce()) {
                routes.insert(
                    command.shard,
                    nonce,
                    partition,
                    clock.mono().saturating_add(ROUTE_TTL),
                );
            }
            let shard = command.shard;
            if handles.get(shard).is_none() {
                continue;
            }
            let line = lines.entry(shard).or_insert_with(|| {
                let (urgent, first) = mpsc::unbounded_channel();
                let (paced, rest) = mpsc::channel(WAITING);
                let sender = |received| {
                    let (handles, clock) = (handles.clone(), Arc::clone(&clock));
                    send_in_order(shard, handles, received, clock, Arc::clone(&stats))
                };
                let _ = tracker.spawn(sender(Received::Urgent(first)));
                let _ = tracker.spawn(sender(Received::Paced(rest)));
                Lines { urgent, paced }
            });
            if !line.push(command) {
                stats.commands.count("failed");
                tracing::warn!(
                    shard,
                    "refused a worker's command: {WAITING} others wait for the shard's outgoing \
                     limit"
                );
            }
        }
        if stale > 0 {
            tracing::warn!(
                stale,
                "dropped worker commands that were over a minute old when they arrived; if this \
                 goes on, compare the clocks of the workers and of this process"
            );
        }
    }
    drop(lines);
    tracker.cancellation().cancel();
    let _ = tracker.shutdown(&*clock, Duration::from_secs(1)).await;
}

/// Whether the sender of `command` stopped waiting for it.
fn is_stale(command: &ShardCommand, clock: &dyn Clock) -> bool {
    let age = clock.wall().as_unix_millis() - command.sent_at.as_unix_millis();
    let age = Duration::from_millis(u64::try_from(age).unwrap_or(0));
    command.kind != CommandKind::Presence && age > MAX_AGE
}

/// Where the commands of one shard wait.
struct Lines {
    /// Presences and voice states: the shard takes them at once and keeps
    /// only the newest of each itself.
    urgent: mpsc::UnboundedSender<ShardCommand>,
    /// The rest, which wait for the shard's outgoing limit.
    paced: mpsc::Sender<ShardCommand>,
}

impl Lines {
    /// Puts `command` in its line; `false` when that is full.
    fn push(&self, command: ShardCommand) -> bool {
        match command.kind {
            CommandKind::Presence | CommandKind::VoiceState => {
                let _ = self.urgent.send(command);
                true
            }
            _ => !matches!(
                self.paced.try_send(command),
                Err(mpsc::error::TrySendError::Full(_))
            ),
        }
    }
}

/// The other end of one of the [`Lines`].
enum Received {
    Urgent(mpsc::UnboundedReceiver<ShardCommand>),
    Paced(mpsc::Receiver<ShardCommand>),
}

impl Received {
    async fn next(&mut self) -> Option<ShardCommand> {
        match self {
            Self::Urgent(commands) => commands.recv().await,
            Self::Paced(commands) => commands.recv().await,
        }
    }
}

/// Sends the commands of one of a shard's lines in the order they were read.
async fn send_in_order(
    shard: u32,
    handles: Handles,
    mut commands: Received,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
) {
    while let Some(command) = commands.next().await {
        let kind = command.kind;
        // It was not when it was read, but the line may have been long.
        if is_stale(&command, &*clock) {
            stats.commands.count("stale");
            tracing::debug!(
                shard,
                ?kind,
                "dropped a worker command that waited too long"
            );
            continue;
        }
        let Some(handle) = handles.get(shard) else {
            continue;
        };
        match command::deliver(&handle, command).await {
            Ok(()) => {
                stats.commands.count("sent");
            }
            Err(error) => {
                stats.commands.count("failed");
                tracing::warn!(shard, ?kind, %error, "a shard could not send a worker's command");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_expire_and_end_with_the_last_chunk() {
        let routes = Routes::default();
        let at = |seconds: u64| Mono::from_nanos(seconds * 1_000_000_000);
        routes.insert(0, "a".into(), 3, at(10));
        routes.insert(1, "a".into(), 5, at(10));
        assert_eq!(routes.route(0, "a", false, at(1)), Some(3));
        assert_eq!(routes.route(2, "a", false, at(1)), None, "per shard");
        assert_eq!(routes.route(0, "a", true, at(1)), Some(3));
        assert_eq!(
            routes.route(0, "a", false, at(1)),
            None,
            "the last chunk ends it"
        );
        assert_eq!(routes.route(1, "a", false, at(11)), None, "expired");
        assert!(routes.is_empty());
    }

    /// A command of `kind`, sent now.
    fn command(op: u8, clock: &dyn Clock) -> ShardCommand {
        let payload = match op {
            3 => r#"{"op":3,"d":{"since":null,"activities":[],"status":"idle","afk":false}}"#,
            4 => concat!(
                r#"{"op":4,"d":{"guild_id":"1","channel_id":"2","#,
                r#""self_mute":false,"self_deaf":false}}"#
            ),
            _ => r#"{"op":8,"d":{"guild_id":"1","query":"","limit":0,"nonce":"n"}}"#,
        };
        ShardCommand::new(0, payload.into(), clock.wall()).unwrap()
    }

    #[test]
    fn a_full_line_refuses_requests_but_no_presence_or_voice_state() {
        let clock = rda_rt::tokio::RealClock::new();
        let (urgent, mut first) = mpsc::unbounded_channel();
        let (paced, mut rest) = mpsc::channel(WAITING);
        let lines = Lines { urgent, paced };
        for _ in 0..WAITING {
            assert!(lines.push(command(8, &clock)));
        }
        assert!(!lines.push(command(8, &clock)), "the line is full");
        assert!(lines.push(command(4, &clock)) && lines.push(command(3, &clock)));
        assert_eq!(first.try_recv().unwrap().kind, CommandKind::VoiceState);
        assert_eq!(first.try_recv().unwrap().kind, CommandKind::Presence);
        rest.close();
        assert_eq!(rest.len(), WAITING);
    }

    #[test]
    fn only_a_presence_never_gets_too_old() {
        let clock = rda_rt::tokio::RealClock::new();
        let mut request = command(8, &clock);
        assert!(!is_stale(&request, &clock));
        let old = clock.wall().as_unix_millis() - 61_000;
        request.sent_at = rda_base::time::Wall::from_unix_millis(old);
        assert!(is_stale(&request, &clock));
        let mut presence = command(3, &clock);
        presence.sent_at = request.sent_at;
        assert!(!is_stale(&presence, &clock));
    }

    #[test]
    fn the_oldest_route_makes_room() {
        let routes = Routes::default();
        let at = |seconds: u64| Mono::from_nanos(seconds * 1_000_000_000);
        for index in 0..MAX_ROUTES {
            routes.insert(0, index.to_string(), 1, at(100 + index as u64));
        }
        routes.insert(0, "new".into(), 2, at(1_000_000));
        assert_eq!(routes.route(0, "0", false, at(1)), None);
        assert_eq!(routes.route(0, "new", false, at(1)), Some(2));
        assert_eq!(routes.route(0, "1", false, at(1)), Some(1));
    }
}
