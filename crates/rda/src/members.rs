//! Requesting guild members over the gateway: [`Client::request_members`]
//! sends a [`MemberRequest`] (opcode 8) on the guild's shard and collects
//! the `GUILD_MEMBERS_CHUNK` events of its answer into [`MemberChunks`].
//!
//! Use it for members the cache does not have, such as every member of a
//! large guild (Discord only sends some of them in `GUILD_CREATE`) or a
//! username lookup. Fetching one known member is cheaper over REST.
//!
//! To load every guild's members into the cache without code, turn on
//! [`ClientBuilder::chunk_guilds`]: the client then requests the member
//! list of each guild whose `GUILD_CREATE` lacks members by itself.
//!
//! [`Client::request_members`]: crate::client::Client::request_members
//! [`ClientBuilder::chunk_guilds`]: crate::client::ClientBuilder::chunk_guilds

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_gateway::shard::control::ShardHandle;
use rda_model::gateway::{GuildMembersChunk, Intents, Presence};
use rda_model::guild::GuildMember;
use rda_model::id::{GuildId, UserId};
use tokio::sync::mpsc::UnboundedReceiver;

pub use rda_gateway::shard::command::{MemberRequest, MemberRequestError};

use crate::error::Result;

pub(crate) mod auto;

/// The longest gap between two chunks of one answer.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long to wait for chunks that arrived already and are still on their way
/// through the client when their shard stops.
const STOPPED_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest a whole answer may take.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the full member list of one guild may be requested.
// discord: discord-api-docs developers/events/gateway-events.mdx,
// "Request Guild Members" and "Rate Limited": requests for all members
// are rate limited per guild (one per 30 seconds, changelog 2025-08-14);
// Discord answers a request over the limit with RATE_LIMITED.
const FULL_LIST_INTERVAL: Duration = Duration::from_secs(30);

/// The answer to a [`MemberRequest`]: every `GUILD_MEMBERS_CHUNK` Discord
/// sent for it, in order.
#[derive(Clone, Debug)]
pub struct MemberChunks {
    guild_id: GuildId,
    nonce: String,
    chunks: Vec<Arc<GuildMembersChunk>>,
}

impl MemberChunks {
    /// The guild the members belong to.
    pub fn guild_id(&self) -> GuildId {
        self.guild_id
    }

    /// The nonce the request was sent with (generated when it had none).
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// The chunks as Discord sent them.
    pub fn chunks(&self) -> &[Arc<GuildMembersChunk>] {
        &self.chunks
    }

    /// Whether every chunk of the answer arrived. Discord numbers them; a
    /// chunk is missing when the client could not read it, which it logs. The
    /// answer then lacks up to 1,000 members (or users
    /// [not found](Self::not_found)) per missing chunk: code that acts on
    /// who is *not* in the list should ask again instead.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::client::Client;
    /// use rda::members::MemberRequest;
    /// use rda::model::id::GuildId;
    ///
    /// # async fn example(client: &Client, guild: GuildId) -> rda::Result {
    /// let answer = client.request_members(MemberRequest::all(guild)).await?;
    /// if !answer.is_complete() {
    ///     println!("got only {} members; asking again later", answer.len());
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn is_complete(&self) -> bool {
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Guild Members Chunk": `chunk_index` counts from 0 to
        // `chunk_count` (exclusive).
        self.missing_chunks() == 0
    }

    /// How many chunks of the answer did not arrive. A chunk a resumed
    /// session repeated counts once.
    fn missing_chunks(&self) -> usize {
        let expected = self.chunks.iter().map(|chunk| chunk.chunk_count).max();
        let expected = usize::try_from(expected.unwrap_or(0)).unwrap_or(0);
        let arrived: std::collections::HashSet<_> =
            self.chunks.iter().map(|chunk| chunk.chunk_index).collect();
        expected.saturating_sub(arrived.len())
    }

    /// Every member in the answer.
    pub fn members(&self) -> impl Iterator<Item = &GuildMember> {
        self.chunks.iter().flat_map(|chunk| chunk.members.iter())
    }

    /// How many members the answer holds.
    pub fn len(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.members.len()).sum()
    }

    /// Whether no member matched.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The members' presences, when the request asked for them.
    pub fn presences(&self) -> impl Iterator<Item = &Presence> {
        self.chunks
            .iter()
            .flat_map(|chunk| chunk.presences.iter().flatten())
    }

    /// The requested user IDs that are not members of the guild, in the
    /// order Discord listed them across the chunks. Empty for a request by
    /// name, and when every requested user is a member.
    pub fn not_found(&self) -> impl Iterator<Item = UserId> + '_ {
        self.chunks
            .iter()
            .flat_map(|chunk| chunk.not_found.iter().flatten().copied())
    }
}

/// A member request could not be answered.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChunkError {
    /// The client is not running, so there is no shard to ask.
    NotRunning,
    /// Asking for the whole member list of this guild is rate limited (by
    /// Discord, or locally to avoid that) until `retry_after` has passed.
    #[non_exhaustive]
    RateLimited {
        /// How long to wait.
        retry_after: Duration,
    },
    /// A request for this guild's whole member list is already running.
    AlreadyRunning,
    /// The answer stopped coming: no chunk for 10 seconds, or 120 seconds
    /// in all.
    #[non_exhaustive]
    TimedOut {
        /// How many chunks had arrived.
        received: usize,
    },
    /// The shard that sent the request stopped before the whole answer had
    /// arrived, because the bot was resharded or shuts down. After a reshard,
    /// asking again goes to the shard that has the guild now.
    #[non_exhaustive]
    ShardStopped {
        /// How many chunks had arrived.
        received: usize,
    },
}

impl fmt::Display for ChunkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => {
                f.write_str("the client is not running; request members while it runs")
            }
            Self::RateLimited { retry_after } => write!(
                f,
                "the member list of this guild was requested too recently; try again in {retry_after:?}"
            ),
            Self::AlreadyRunning => f.write_str(
                "the member list of this guild is being requested already; wait for that answer",
            ),
            Self::TimedOut { received } => write!(
                f,
                "Discord stopped answering the member request after {received} chunks; try again later"
            ),
            Self::ShardStopped { received } => write!(
                f,
                "the shard that requested the members stopped after {received} chunks of the \
                 answer; ask again"
            ),
        }
    }
}

impl std::error::Error for ChunkError {}

/// The per-guild state of full member list requests.
#[derive(Debug, Default)]
struct FullList {
    /// No full list request before this time.
    blocked_until: Option<Mono>,
    running: bool,
}

/// The client's member requests: nonces and the full-list limits.
#[derive(Debug, Default)]
pub(crate) struct MemberRequests {
    counter: AtomicU64,
    full_lists: std::sync::Mutex<HashMap<GuildId, FullList>>,
}

impl MemberRequests {
    fn full_lists(&self) -> std::sync::MutexGuard<'_, HashMap<GuildId, FullList>> {
        self.full_lists
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A nonce of 16 hex characters, unique in this process.
    fn nonce(&self, now: Mono) -> String {
        let count = self.counter.fetch_add(1, Ordering::Relaxed);
        // The clock part keeps nonces apart across client restarts.
        format!("{:08x}{:08x}", now.as_nanos() as u32, count as u32)
    }

    /// Starts a full list request for `guild` at `now`.
    fn start_full_list(&self, guild: GuildId, now: Mono) -> Result<(), ChunkError> {
        let mut lists = self.full_lists();
        let list = lists.entry(guild).or_default();
        if list.running {
            return Err(ChunkError::AlreadyRunning);
        }
        if let Some(until) = list.blocked_until
            && until > now
        {
            return Err(ChunkError::RateLimited {
                retry_after: until.saturating_duration_since(now),
            });
        }
        list.running = true;
        list.blocked_until = Some(now.saturating_add(FULL_LIST_INTERVAL));
        Ok(())
    }

    /// Ends a full list request; `blocked_until` extends the block (after
    /// a RATE_LIMITED answer).
    fn end_full_list(&self, guild: GuildId, blocked_until: Option<Mono>) {
        let mut lists = self.full_lists();
        if let Some(list) = lists.get_mut(&guild) {
            list.running = false;
            if let Some(until) = blocked_until {
                list.blocked_until = Some(list.blocked_until.map_or(until, |at| at.max(until)));
            }
        }
    }
}

/// Clears the running flag of a full list request however it ends.
struct Running<'a> {
    requests: &'a MemberRequests,
    guild: GuildId,
    blocked_until: Option<Mono>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.requests.end_full_list(self.guild, self.blocked_until);
    }
}

/// What member requests need from the client; among the shared values, so
/// that handlers can send them too.
pub(crate) struct MemberSource {
    pub(crate) requests: MemberRequests,
    pub(crate) waiters: Arc<crate::event::EventWaiters>,
    pub(crate) shards: Arc<std::sync::Mutex<Vec<ShardHandle>>>,
    /// Set when the client knows them all.
    pub(crate) intents: std::sync::OnceLock<Intents>,
    pub(crate) clock: Arc<dyn Clock>,
}

/// Sends `request` on its guild's shard and collects the answer.
pub(crate) async fn request(
    context: &MemberSource,
    mut request: MemberRequest,
) -> Result<MemberChunks> {
    request.validate(context.intents.get().copied().unwrap_or(Intents::empty()))?;
    let shards = context
        .shards
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let guild = request.guild_id();
    let total = std::num::NonZeroU32::new(u32::try_from(shards.len()).unwrap_or(u32::MAX))
        .ok_or(ChunkError::NotRunning)?;
    let shard = shards
        .get(usize::try_from(guild.shard_id(total)).unwrap_or(usize::MAX))
        .ok_or(ChunkError::NotRunning)?;
    let clock = &context.clock;
    let nonce = match request.nonce_value() {
        Some(nonce) => nonce.to_owned(),
        None => {
            let nonce = context.requests.nonce(clock.mono());
            request = request.nonce(nonce.clone());
            nonce
        }
    };
    let mut running = if request.is_full_list() {
        context.requests.start_full_list(guild, clock.mono())?;
        Some(Running {
            requests: &context.requests,
            guild,
            blocked_until: None,
        })
    } else {
        None
    };
    // Registered before sending, so no chunk can be missed.
    let waiters = &context.waiters;
    let wanted = nonce.clone();
    let mut chunks = waiters.register_many(move |chunk: &crate::event::GuildMembersChunk| {
        chunk.guild_id == guild
            && chunk
                .nonce
                .as_ref()
                .is_some_and(|n| n.to_string() == wanted)
    })?;
    let wanted = nonce.clone();
    let mut limited = waiters.register_many(move |limited: &crate::event::RateLimited| {
        // discord: discord-api-docs developers/events/gateway-events.mdx,
        // "Rate Limited": for opcode 8, `meta` holds the guild and nonce.
        limited
            .request_guild_members()
            .and_then(|meta| meta.nonce.as_ref())
            .is_some_and(|n| n.to_string() == wanted)
    })?;
    shard.request_members(&request).await?;
    // The next shard of the guild does not know the request.
    let stopped = shard.closed();
    let answer = collect(&**clock, stopped, &mut chunks, &mut limited).await;
    if let Err(ChunkError::RateLimited { retry_after }) = &answer {
        tracing::warn!(guild = %guild, ?retry_after, "Discord rate limited a member request");
        if let Some(running) = &mut running {
            running.blocked_until = Some(clock.mono().saturating_add(*retry_after));
        }
    }
    let answer = MemberChunks {
        guild_id: guild,
        nonce,
        chunks: answer?,
    };
    let missing = answer.missing_chunks();
    if missing > 0 {
        tracing::warn!(
            guild = %guild,
            missing,
            received = answer.chunks.len(),
            "chunks of a member request were lost; the answer lacks their members"
        );
    }
    Ok(answer)
}

/// Waits for the chunks of an answer, up to the last one. `stopped` completes
/// when the shard that sent the request stops.
async fn collect(
    clock: &dyn Clock,
    stopped: impl Future<Output = ()>,
    chunks: &mut UnboundedReceiver<crate::event::GuildMembersChunk>,
    limited: &mut UnboundedReceiver<crate::event::RateLimited>,
) -> Result<Vec<Arc<GuildMembersChunk>>, ChunkError> {
    let mut stopped = std::pin::pin!(stopped);
    let mut is_stopped = false;
    let deadline = clock.mono().saturating_add(TOTAL_TIMEOUT);
    let mut received: Vec<Arc<GuildMembersChunk>> = Vec::new();
    loop {
        let idle = if is_stopped {
            STOPPED_TIMEOUT
        } else {
            IDLE_TIMEOUT
        };
        tokio::select! {
            chunk = chunks.recv() => {
                let Some(chunk) = chunk else {
                    return Err(ChunkError::NotRunning);
                };
                let done = chunk.chunk_index.saturating_add(1) >= chunk.chunk_count;
                received.push(chunk.into_payload());
                if done {
                    return Ok(received);
                }
            }
            limited = limited.recv() => {
                let Some(limited) = limited else {
                    return Err(ChunkError::NotRunning);
                };
                let retry_after = Duration::try_from_secs_f64(limited.retry_after.max(0.0))
                    .unwrap_or(FULL_LIST_INTERVAL);
                return Err(ChunkError::RateLimited { retry_after });
            }
            () = &mut stopped, if !is_stopped => is_stopped = true,
            () = clock.sleep(idle) => {
                let received = received.len();
                return Err(if is_stopped {
                    ChunkError::ShardStopped { received }
                } else {
                    ChunkError::TimedOut { received }
                });
            }
            () = clock.sleep_until(deadline) => {
                return Err(ChunkError::TimedOut { received: received.len() });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Mono {
        Mono::from_nanos(secs * 1_000_000_000)
    }

    #[test]
    fn full_lists_are_single_flight_and_limited_per_guild() {
        let requests = MemberRequests::default();
        let guild = GuildId::new(1).unwrap();
        let other = GuildId::new(2).unwrap();
        requests.start_full_list(guild, at(0)).unwrap();
        assert_eq!(
            requests.start_full_list(guild, at(1)),
            Err(ChunkError::AlreadyRunning)
        );
        requests.start_full_list(other, at(1)).unwrap();
        requests.end_full_list(guild, None);
        assert_eq!(
            requests.start_full_list(guild, at(10)),
            Err(ChunkError::RateLimited {
                retry_after: Duration::from_secs(20)
            })
        );
        requests.start_full_list(guild, at(30)).unwrap();
        // Discord asked for a longer wait.
        requests.end_full_list(guild, Some(at(100)));
        assert_eq!(
            requests.start_full_list(guild, at(60)),
            Err(ChunkError::RateLimited {
                retry_after: Duration::from_secs(40)
            })
        );
        assert_ne!(requests.nonce(at(0)), requests.nonce(at(0)));
        assert_eq!(requests.nonce(at(0)).len(), 16);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stopped_shard_ends_the_wait_for_its_answer() {
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::UNIX_EPOCH);
        let (_open, mut chunks) = tokio::sync::mpsc::unbounded_channel();
        let (_open_too, mut limited) = tokio::sync::mpsc::unbounded_channel();
        for (stopped, waited, expected) in [
            (true, 1, ChunkError::ShardStopped { received: 0 }),
            (false, 10, ChunkError::TimedOut { received: 0 }),
        ] {
            let start = clock.mono();
            let shard = async {
                if !stopped {
                    std::future::pending::<()>().await;
                }
            };
            let waiting = collect(&clock, shard, &mut chunks, &mut limited);
            let mut waiting = std::pin::pin!(waiting);
            let answer = loop {
                tokio::select! {
                    biased;
                    answer = &mut waiting => break answer,
                    () = clock.advance(Duration::from_millis(500)) => {}
                }
            };
            assert_eq!(answer.unwrap_err(), expected);
            let took = clock.mono().saturating_duration_since(start);
            assert_eq!(took.as_secs(), waited);
        }
    }

    #[test]
    fn not_found_lists_the_missing_users_of_every_chunk() {
        // discord: discord-api-docs developers/reference.mdx, "Snowflakes":
        // an ID the request sent as a number comes back as a number.
        let chunk = |index: u8, not_found: &str| {
            let json = format!(
                r#"{{"guild_id":"1","members":[],"chunk_index":{index},"chunk_count":2,
                    "nonce":"n","not_found":[{not_found}]}}"#
            );
            Arc::new(serde_json::from_str::<GuildMembersChunk>(&json).unwrap())
        };
        let answer = MemberChunks {
            guild_id: GuildId::new(1).unwrap(),
            nonce: "n".to_owned(),
            chunks: vec![chunk(0, r#""41771983423143937""#), chunk(1, "123123")],
        };
        assert!(answer.is_complete());
        let missing: Vec<u64> = answer.not_found().map(UserId::get).collect();
        assert_eq!(missing, [41_771_983_423_143_937, 123_123]);
    }

    /// The answer to a request, of the chunks with `indexes` of `count`.
    pub(super) fn answer(indexes: &[u8], count: u8) -> MemberChunks {
        let chunk = |index: &u8| {
            let json = format!(
                r#"{{"guild_id":"1","members":[],"chunk_index":{index},"chunk_count":{count}}}"#
            );
            Arc::new(serde_json::from_str::<GuildMembersChunk>(&json).unwrap())
        };
        MemberChunks {
            guild_id: GuildId::new(1).unwrap(),
            nonce: "n".to_owned(),
            chunks: indexes.iter().map(chunk).collect(),
        }
    }

    #[test]
    fn an_answer_with_a_lost_chunk_is_not_complete() {
        assert!(answer(&[0, 1, 2], 3).is_complete());
        assert!(!answer(&[0, 2], 3).is_complete());
        assert!(!answer(&[0, 0, 2], 3).is_complete(), "a repeated chunk");
    }
}
