//! Automatic member requests (opt-in with
//! [`ClientBuilder::chunk_guilds`](crate::client::ClientBuilder::chunk_guilds)):
//! every guild whose `GUILD_CREATE` lacks members gets a full member list
//! request, so the `GUILD_MEMBERS_CHUNK` answers fill the cache.
//!
//! An observer on the event path ([`Observed`]) turns events into
//! [`Notice`]s; one worker per shard ([`run_shard`]) keeps that shard's
//! queue and sends one request at a time, at most one a second, so the
//! requests use at most half of the connection's outgoing limit and leave
//! the rest to presence updates, voice and the bot's own requests.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
use rda_model::gateway::{DispatchEvent, GuildCreate};
use rda_model::id::GuildId;
use tokio::sync::mpsc;

use super::{ChunkError, MemberChunks};

/// The least time between the starts of two automatic requests on one
/// shard.
// discord: discord-api-docs developers/events/gateway.mdx, "Rate Limiting":
// 120 gateway commands per connection every 60 seconds; one a second
// leaves half of that to the other commands.
pub(crate) const INTERVAL: Duration = Duration::from_secs(1);

/// How often a request that timed out or failed is tried again.
const RETRIES: u8 = 1;

/// What the shard workers learn from the event path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The guild's members are incomplete: its `GUILD_CREATE` held fewer
    /// members than its member count, or it was restored over REST.
    Incomplete(GuildId),
    /// The bot left the guild, or it became unavailable: forget it.
    Gone(GuildId),
    /// A new session started (`READY`): the requests of the old one are
    /// void, and each guild's `GUILD_CREATE` arrives again.
    NewSession,
    /// The connection ended: send nothing until it is back.
    Disconnected,
    /// The session resumed: go on where it stopped.
    Resumed,
}

impl Notice {
    /// The notice `payload` gives, if any.
    fn of(payload: &Payload) -> Option<Self> {
        match payload {
            Payload::Event(DispatchEvent::GuildCreate(guild)) => match &**guild {
                // discord: discord-api-docs developers/events/gateway-events.mdx,
                // "Request Guild Members" and "Guild Create": a large guild,
                // or any guild without the GUILD_PRESENCES intent, comes
                // with only some of its `member_count` members.
                GuildCreate::Available(guild) => {
                    let sent = i64::try_from(guild.members.len()).unwrap_or(i64::MAX);
                    (sent < guild.member_count).then_some(Self::Incomplete(guild.id))
                }
                _ => None,
            },
            Payload::Event(DispatchEvent::GuildDelete(guild)) => Some(Self::Gone(guild.id)),
            Payload::Event(DispatchEvent::Ready(_)) => Some(Self::NewSession),
            Payload::Event(DispatchEvent::Resumed) => Some(Self::Resumed),
            Payload::Lifecycle(Lifecycle::Disconnected { .. }) => Some(Self::Disconnected),
            // A restored guild has its structure but not its members.
            Payload::Lifecycle(Lifecycle::GuildRefilled { guild_id }) => {
                Some(Self::Incomplete(*guild_id))
            }
            _ => None,
        }
    }
}

/// Passes events on and sends their [`Notice`]s, tagged with the shard,
/// to the coordinator.
pub(crate) struct Observed {
    pub(crate) notices: mpsc::UnboundedSender<(u32, Notice)>,
    pub(crate) inner: Arc<dyn Dispatch>,
}

impl Dispatch for Observed {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        if let Some(notice) = Notice::of(&envelope.payload) {
            // An event offered again after an overflow repeats its notice;
            // the worker ignores a guild it already knows. A closed
            // channel means the client is stopping.
            let _ = self.notices.send((envelope.shard, notice));
        }
        self.inner.try_dispatch(envelope)
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

/// How one request ended, as far as the worker cares.
#[derive(Debug, PartialEq)]
pub(crate) enum Attempt {
    /// The answer arrived with this many members.
    Done(usize),
    /// Asking again is possible after this long.
    RateLimited(Duration),
    /// The shard is not connected: ask again once it is.
    Inactive,
    /// Not worth asking again in this session: the bot's own full request
    /// for the guild runs, or the client stops.
    Skip,
    /// Failed (timed out, for example): ask once more.
    Failed(String),
}

impl Attempt {
    /// Classifies the result of [`Client::request_members`](crate::client::Client::request_members).
    pub(crate) fn of(result: crate::Result<MemberChunks>) -> Self {
        let error = match result {
            Ok(answer) if answer.is_complete() => return Self::Done(answer.len()),
            Ok(_) => return Self::Failed("chunks of the answer were lost".to_owned()),
            Err(error) => error,
        };
        if let Some(error) = error.downcast_ref::<ChunkError>() {
            return match error {
                ChunkError::RateLimited { retry_after } => Self::RateLimited(*retry_after),
                ChunkError::AlreadyRunning | ChunkError::NotRunning => Self::Skip,
                other => Self::Failed(other.to_string()),
            };
        }
        if let Some(error) =
            error.downcast_ref::<rda_gateway::shard::outbound::GatewayCommandError>()
        {
            use rda_gateway::shard::outbound::GatewayCommandError as Command;
            return match error {
                Command::SessionInactive | Command::Unavailable => Self::Inactive,
                Command::ShardStopped => Self::Skip,
                other => Self::Failed(other.to_string()),
            };
        }
        Self::Failed(error.to_string())
    }
}

/// Sends the request for one guild and reports how it went.
pub(crate) type Fetch =
    Arc<dyn Fn(GuildId) -> Pin<Box<dyn Future<Output = Attempt> + Send>> + Send + Sync>;

/// The guilds of a shard whose cached members are fewer than they have,
/// asked once when the shard resumes a session of an earlier process.
pub(crate) type Restored = Arc<dyn Fn(u32) -> Vec<GuildId> + Send + Sync>;

/// Hands each notice to its shard's worker, starting the worker on the
/// shard's first notice. Ends when every [`Observed`] is gone or `stop`
/// completes.
pub(crate) async fn coordinate(
    mut notices: mpsc::UnboundedReceiver<(u32, Notice)>,
    fetch: Fetch,
    restored: Restored,
    clock: Arc<dyn Clock>,
    spawn: impl Fn(Pin<Box<dyn Future<Output = ()> + Send>>),
    stop: impl Future<Output = ()>,
) {
    let mut workers: HashMap<u32, mpsc::UnboundedSender<Notice>> = HashMap::new();
    let mut stop = std::pin::pin!(stop);
    loop {
        let (shard, notice) = tokio::select! {
            notice = notices.recv() => match notice {
                Some(notice) => notice,
                None => return,
            },
            () = &mut stop => return,
        };
        let worker = workers.entry(shard).or_insert_with(|| {
            let (sender, receiver) = mpsc::unbounded_channel();
            spawn(Box::pin(run_shard(
                shard,
                receiver,
                Arc::clone(&fetch),
                Arc::clone(&restored),
                Arc::clone(&clock),
            )));
            sender
        });
        // Dropping the senders when this returns ends the workers.
        let _ = worker.send(notice);
    }
}

/// One shard's queue of guilds to request.
#[derive(Debug, Default)]
struct Queue {
    /// Guilds waiting, with the attempts they already had.
    waiting: VecDeque<(GuildId, u8)>,
    /// Guilds waiting for a rate limit, with when they may go again.
    delayed: Vec<(Mono, GuildId, u8)>,
    /// Every guild queued, delayed, in flight or done in this session.
    known: HashSet<GuildId>,
    /// Whether the shard is connected.
    connected: bool,
    /// Whether this process saw the session start, or took over the guilds
    /// of a session it did not see start.
    started: bool,
}

impl Queue {
    fn apply(&mut self, notice: Notice) {
        match notice {
            Notice::Incomplete(guild) => {
                if self.known.insert(guild) {
                    self.waiting.push_back((guild, 0));
                }
            }
            Notice::Gone(guild) => {
                self.known.remove(&guild);
                self.waiting.retain(|(queued, _)| *queued != guild);
                self.delayed.retain(|(_, delayed, _)| *delayed != guild);
            }
            Notice::NewSession => {
                self.waiting.clear();
                self.delayed.clear();
                self.known.clear();
                self.connected = true;
                self.started = true;
            }
            Notice::Disconnected => self.connected = false,
            Notice::Resumed => self.connected = true,
        }
    }

    /// Applies `notice` of `shard`. The first one that says the shard
    /// resumed a session this process did not start queues the guilds whose
    /// members an earlier process did not finish: a resumed session sends no
    /// `GUILD_CREATE` that would name them.
    fn take(&mut self, notice: Notice, shard: u32, restored: &Restored) {
        self.apply(notice);
        if notice == Notice::Resumed && !std::mem::replace(&mut self.started, true) {
            for guild in restored(shard) {
                self.apply(Notice::Incomplete(guild));
            }
        }
    }

    /// Moves the delayed guilds that are due at `now` to the queue.
    fn promote(&mut self, now: Mono) {
        let (due, later) = std::mem::take(&mut self.delayed)
            .into_iter()
            .partition::<Vec<_>, _>(|(at, _, _)| *at <= now);
        self.delayed = later;
        self.waiting.extend(
            due.into_iter()
                .map(|(_, guild, attempts)| (guild, attempts)),
        );
    }
}

/// Requests the members of the guilds `notices` name for `shard`, one at
/// a time.
pub(crate) async fn run_shard(
    shard: u32,
    mut notices: mpsc::UnboundedReceiver<Notice>,
    fetch: Fetch,
    restored: Restored,
    clock: Arc<dyn Clock>,
) {
    // The first notice comes with the shard's READY, or with the RESUMED
    // of a session from an earlier process.
    let mut queue = Queue::default();
    let mut next_start = clock.mono();
    loop {
        let now = clock.mono();
        queue.promote(now);
        if queue.connected
            && next_start <= now
            && let Some((guild, attempts)) = queue.waiting.pop_front()
        {
            let mut request = fetch(guild);
            let attempt = loop {
                tokio::select! {
                    attempt = &mut request => break Some(attempt),
                    notice = notices.recv() => match notice {
                        None => return,
                        // Dropping the request cancels it: its chunks
                        // belong to the old session.
                        Some(Notice::NewSession) => {
                            queue.apply(Notice::NewSession);
                            break None;
                        }
                        Some(Notice::Gone(gone)) if gone == guild => {
                            queue.apply(Notice::Gone(gone));
                            break None;
                        }
                        // A resumed session replays the chunks missed
                        // while disconnected, so the request goes on.
                        Some(notice) => queue.take(notice, shard, &restored),
                    },
                }
            };
            next_start = clock.mono().saturating_add(INTERVAL);
            if let Some(attempt) = attempt {
                settle(&mut queue, shard, guild, attempts, attempt, clock.mono());
            }
            continue;
        }
        let wake = queue
            .delayed
            .iter()
            .map(|(at, _, _)| *at)
            .chain((queue.connected && !queue.waiting.is_empty()).then_some(next_start))
            .min();
        tokio::select! {
            notice = notices.recv() => match notice {
                Some(notice) => queue.take(notice, shard, &restored),
                None => return,
            },
            () = sleep_until(&clock, wake) => {}
        }
    }
}

/// Sleeps until `wake`, or forever without one.
async fn sleep_until(clock: &Arc<dyn Clock>, wake: Option<Mono>) {
    match wake {
        Some(at) => clock.sleep_until(at).await,
        None => std::future::pending().await,
    }
}

/// Records how the request for `guild` ended.
fn settle(
    queue: &mut Queue,
    shard: u32,
    guild: GuildId,
    attempts: u8,
    attempt: Attempt,
    now: Mono,
) {
    match attempt {
        Attempt::Done(members) => {
            tracing::debug!(shard, guild = %guild, members, "requested the guild's members");
        }
        Attempt::RateLimited(retry_after) => {
            queue
                .delayed
                .push((now.saturating_add(retry_after), guild, attempts));
        }
        Attempt::Inactive => queue.waiting.push_front((guild, attempts)),
        Attempt::Skip => {}
        Attempt::Failed(reason) if attempts < RETRIES => {
            tracing::debug!(shard, guild = %guild, %reason, "member request failed; asking again");
            queue.waiting.push_back((guild, attempts.saturating_add(1)));
        }
        Attempt::Failed(reason) => {
            // Stays known: the guild's next GUILD_CREATE in a new session
            // asks again.
            tracing::warn!(
                shard,
                guild = %guild,
                %reason,
                "could not request the guild's members; the cache lacks some of them until the \
                 next session"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use tokio::sync::oneshot;

    use super::*;

    fn guild(id: u64) -> GuildId {
        GuildId::new(id).unwrap()
    }

    /// One request the worker sent: its guild, when, and where to answer.
    struct Call {
        guild: GuildId,
        at: Mono,
        answer: oneshot::Sender<Attempt>,
    }

    /// A worker for shard 0 whose requests arrive on the returned channel.
    fn worker(
        clock: &Arc<dyn Clock>,
    ) -> (mpsc::UnboundedSender<Notice>, mpsc::UnboundedReceiver<Call>) {
        worker_with(clock, &[])
    }

    /// A [`worker`] whose cache was restored with the members of the guilds
    /// `restored` missing.
    fn worker_with(
        clock: &Arc<dyn Clock>,
        restored: &[u64],
    ) -> (mpsc::UnboundedSender<Notice>, mpsc::UnboundedReceiver<Call>) {
        let restored: Vec<GuildId> = restored.iter().map(|&id| guild(id)).collect();
        let restored: Restored = Arc::new(move |_| restored.clone());
        let (calls, received) = mpsc::unbounded_channel();
        let fetch_clock = Arc::clone(clock);
        let fetch: Fetch = Arc::new(move |guild| {
            let (answer, answered) = oneshot::channel();
            let _ = calls.send(Call {
                guild,
                at: fetch_clock.mono(),
                answer,
            });
            Box::pin(async move { answered.await.unwrap_or(Attempt::Skip) })
        });
        let (notices, receiver) = mpsc::unbounded_channel();
        tokio::spawn(run_shard(0, receiver, fetch, restored, Arc::clone(clock)));
        (notices, received)
    }

    fn clock() -> Arc<dyn Clock> {
        Arc::new(TestClock::new(Wall::from_unix_millis(0)))
    }

    #[tokio::test(start_paused = true)]
    async fn guilds_go_one_at_a_time_a_second_apart() {
        let clock = clock();
        let (notices, mut calls) = worker(&clock);
        notices.send(Notice::Incomplete(guild(1))).unwrap();
        notices.send(Notice::NewSession).unwrap();
        for id in [1, 2, 2, 3] {
            notices.send(Notice::Incomplete(guild(id))).unwrap();
        }
        let start = clock.mono();
        let first = calls.recv().await.unwrap();
        assert_eq!(first.guild, guild(1));
        // Nothing else goes out while the first answer is pending.
        clock.sleep(Duration::from_secs(5)).await;
        assert!(calls.try_recv().is_err());
        first.answer.send(Attempt::Done(3)).unwrap();
        let answered = clock.mono();
        let second = calls.recv().await.unwrap();
        assert_eq!(second.guild, guild(2));
        assert_eq!(second.at, answered.saturating_add(INTERVAL));
        second.answer.send(Attempt::Done(1)).unwrap();
        let third = calls.recv().await.unwrap();
        assert_eq!(
            third.guild,
            guild(3),
            "a repeated notice is not queued twice"
        );
        third.answer.send(Attempt::Done(1)).unwrap();
        // A guild done in this session is not asked for again.
        notices.send(Notice::Incomplete(guild(1))).unwrap();
        clock.sleep(Duration::from_secs(5)).await;
        assert!(calls.try_recv().is_err());
        assert!(start < answered);
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_session_cancels_the_request_and_empties_the_queue() {
        let clock = clock();
        let (notices, mut calls) = worker(&clock);
        notices.send(Notice::NewSession).unwrap();
        notices.send(Notice::Incomplete(guild(1))).unwrap();
        notices.send(Notice::Incomplete(guild(2))).unwrap();
        let mut first = calls.recv().await.unwrap();
        notices.send(Notice::NewSession).unwrap();
        first.answer.closed().await;
        clock.sleep(Duration::from_secs(5)).await;
        assert!(
            calls.try_recv().is_err(),
            "guild 2 belonged to the old session"
        );
        // The new session's GUILD_CREATE asks again.
        notices.send(Notice::Incomplete(guild(1))).unwrap();
        assert_eq!(calls.recv().await.unwrap().guild, guild(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_departed_guild_is_dropped_even_in_flight() {
        let clock = clock();
        let (notices, mut calls) = worker(&clock);
        notices.send(Notice::NewSession).unwrap();
        for id in [1, 2, 3] {
            notices.send(Notice::Incomplete(guild(id))).unwrap();
        }
        let mut first = calls.recv().await.unwrap();
        notices.send(Notice::Gone(guild(2))).unwrap();
        notices.send(Notice::Gone(guild(1))).unwrap();
        first.answer.closed().await;
        assert_eq!(calls.recv().await.unwrap().guild, guild(3));
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limits_failures_and_disconnects_retry() {
        let clock = clock();
        let (notices, mut calls) = worker(&clock);
        notices.send(Notice::NewSession).unwrap();
        notices.send(Notice::Incomplete(guild(1))).unwrap();
        notices.send(Notice::Incomplete(guild(2))).unwrap();

        let call = calls.recv().await.unwrap();
        let limited = clock.mono();
        call.answer
            .send(Attempt::RateLimited(Duration::from_secs(30)))
            .unwrap();
        // Guild 2 goes meanwhile; it fails twice and is given up.
        let call = calls.recv().await.unwrap();
        assert_eq!(call.guild, guild(2));
        call.answer
            .send(Attempt::Failed("timed out".into()))
            .unwrap();
        let call = calls.recv().await.unwrap();
        assert_eq!(call.guild, guild(2));
        call.answer
            .send(Attempt::Failed("timed out".into()))
            .unwrap();

        let call = calls.recv().await.unwrap();
        assert_eq!(call.guild, guild(1));
        assert_eq!(call.at, limited.saturating_add(Duration::from_secs(30)));
        // Disconnected: the request waits for the session to resume.
        notices.send(Notice::Disconnected).unwrap();
        call.answer.send(Attempt::Inactive).unwrap();
        clock.sleep(Duration::from_secs(60)).await;
        assert!(calls.try_recv().is_err());
        notices.send(Notice::Resumed).unwrap();
        let call = calls.recv().await.unwrap();
        assert_eq!(call.guild, guild(1));
        call.answer.send(Attempt::Done(10)).unwrap();
        clock.sleep(Duration::from_secs(60)).await;
        assert!(calls.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_of_an_earlier_process_goes_on_with_the_guilds_it_left() {
        let clock = clock();
        let (notices, mut calls) = worker_with(&clock, &[1, 2]);
        notices.send(Notice::Incomplete(guild(2))).unwrap();
        notices.send(Notice::Resumed).unwrap();
        for id in [2, 1] {
            let call = calls.recv().await.unwrap();
            assert_eq!(call.guild, guild(id));
            call.answer.send(Attempt::Done(3)).unwrap();
        }
        // A later resume is of this process's own session.
        notices.send(Notice::Disconnected).unwrap();
        notices.send(Notice::Resumed).unwrap();
        clock.sleep(Duration::from_secs(5)).await;
        assert!(calls.try_recv().is_err());

        // A new session names its guilds itself.
        let (notices, mut calls) = worker_with(&clock, &[1]);
        notices.send(Notice::NewSession).unwrap();
        notices.send(Notice::Resumed).unwrap();
        clock.sleep(Duration::from_secs(5)).await;
        assert!(calls.try_recv().is_err());
    }

    #[test]
    fn guild_creates_with_missing_members_are_incomplete() {
        let guild_create = |member_count: u32| {
            let mut json: serde_json::Value = serde_json::from_str(include_str!(
                "../../../rda-model/tests/fixtures/guild_create.json"
            ))
            .unwrap();
            json["member_count"] = member_count.into();
            let json = json.to_string();
            Payload::Event(
                DispatchEvent::from_json(
                    rda_model::gateway::EventKind::GuildCreate,
                    &mut json.into_bytes(),
                )
                .unwrap(),
            )
        };
        let id = guild(197_038_439_483_310_086);
        assert_eq!(Notice::of(&guild_create(1)), None);
        assert_eq!(Notice::of(&guild_create(5)), Some(Notice::Incomplete(id)));
        assert_eq!(
            Notice::of(&Payload::Lifecycle(Lifecycle::GuildRefilled {
                guild_id: id
            })),
            Some(Notice::Incomplete(id))
        );
        assert_eq!(
            Notice::of(&Payload::Event(DispatchEvent::Resumed)),
            Some(Notice::Resumed)
        );
    }

    #[test]
    fn errors_map_to_attempts() {
        let error = |error: ChunkError| Attempt::of(Err(error.into()));
        assert_eq!(
            error(ChunkError::RateLimited {
                retry_after: Duration::from_secs(3)
            }),
            Attempt::RateLimited(Duration::from_secs(3))
        );
        assert_eq!(error(ChunkError::AlreadyRunning), Attempt::Skip);
        assert!(matches!(
            error(ChunkError::TimedOut { received: 0 }),
            Attempt::Failed(_)
        ));
        let lost = Attempt::of(Ok(crate::members::tests::answer(&[0, 2], 3)));
        assert!(matches!(lost, Attempt::Failed(_)), "asked once more");
        let inactive = Attempt::of(Err(
            rda_gateway::shard::outbound::GatewayCommandError::SessionInactive.into(),
        ));
        assert_eq!(inactive, Attempt::Inactive);
    }
}
