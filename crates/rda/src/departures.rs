//! Finds the guilds the bot left while it was not running.
//!
//! Discord tells a bot that it left a guild only while the bot is connected.
//! To notice the others, the guilds the bot is in are kept in its store, and
//! each `READY`, which lists the guilds of a shard, is compared with them.
//!
//! A handler deletes data when a guild is gone, so a wrong report is worse
//! than a late one: a guild that is missing in the list is only reported
//! once Discord has confirmed that the bot is not in it. A guild stays
//! stored until all handlers of the report ended well, also when the bot was
//! told of it by Discord: a report comes at least once, and again at the next
//! start when a handler failed or the process ended in between.

use std::collections::{BTreeSet, HashSet};
use std::num::NonZeroU32;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda_base::time::Clock;
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_model::id::{ApplicationId, GuildId};
use rda_store::Expect;
use tokio::sync::mpsc;

use crate::error::Result;
use crate::store::Store;

/// Over how many entries of the store the guilds are spread, so that a join
/// does not rewrite the list of a large bot. Never change it: the entries
/// of an earlier version would not be found.
const PARTS: u64 = 32;

/// How often something is tried: a change to an entry that other processes
/// change too, or a report to handlers that do not keep up.
const ATTEMPTS: usize = 16;

/// How long to wait before a report is tried again.
const PAUSE: Duration = Duration::from_secs(1);

/// What a shard said about the bot's guilds.
#[derive(Debug)]
pub(crate) enum Note {
    /// `READY` of shard `shard` of `total` listed `guilds`.
    Listed {
        shard: u32,
        total: NonZeroU32,
        guilds: HashSet<GuildId>,
    },
    /// The bot is in the guild.
    Present(GuildId),
    /// The bot left the guild, and its handlers are told.
    Left(GuildId),
    /// The handlers that were told of leaving the guild all ended well.
    Handled(GuildId),
}

/// The handlers of one guild that was left, which are done with it when each
/// ended well.
pub(crate) struct Told {
    notes: mpsc::UnboundedSender<Note>,
    guild: GuildId,
    /// How many handlers have not ended well.
    open: AtomicUsize,
}

impl Told {
    /// `handlers` handlers, at least one, are told that the bot left
    /// `guild`.
    pub(crate) fn new(
        notes: mpsc::UnboundedSender<Note>,
        guild: GuildId,
        handlers: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            notes,
            guild,
            open: AtomicUsize::new(handlers),
        })
    }

    /// One handler ended well.
    pub(crate) fn succeeded(&self) {
        if self.open.fetch_sub(1, Ordering::AcqRel) == 1 {
            // It is gone when the client shuts down: the guild stays stored
            // then, and is reported again.
            let _ = self.notes.send(Note::Handled(self.guild));
        }
    }
}

/// What this run of the client knows of the stored guilds.
#[derive(Default)]
struct Known {
    /// Stored already. Every start sends all guilds, and most are.
    stored: HashSet<GuildId>,
    /// Left, and still stored until the handlers are done.
    left: HashSet<GuildId>,
}

/// The guilds of the bot in its store.
pub(crate) struct Departures {
    pub(crate) store: Store,
    pub(crate) http: Http,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) dispatch: Arc<dyn Dispatch>,
    pub(crate) application: ApplicationId,
    /// Discord's `max_concurrency` for the bot.
    pub(crate) max_concurrency: u32,
}

impl Departures {
    /// Follows `notes` until `stop`.
    pub(crate) async fn run(
        self,
        mut notes: mpsc::UnboundedReceiver<Note>,
        stop: impl Future<Output = ()>,
    ) {
        let mut known = Known::default();
        let mut stop = pin!(stop);
        let cut_off = loop {
            let note = tokio::select! {
                () = &mut stop => break None,
                note = notes.recv() => note,
            };
            let Some(note) = note else { return };
            // Many guilds may have to be looked for: a shutdown does not wait
            // for that.
            tokio::select! {
                () = &mut stop => break Some(note),
                done = self.follow(&note, &mut known, false) => warn_of(done),
            }
        };
        // What is known already is still stored, without looking for more.
        notes.close();
        let mut next = cut_off;
        while let Some(note) = match next.take() {
            Some(note) => Some(note),
            None => notes.recv().await,
        } {
            let done = self.follow(&note, &mut known, true).await;
            warn_of(done);
        }
    }

    async fn follow(&self, note: &Note, known: &mut Known, stopping: bool) -> Result {
        match note {
            Note::Present(guild) => {
                known.left.remove(guild);
                if !known.stored.contains(guild) {
                    self.change(part_of(*guild), &[*guild], &[]).await?;
                    known.stored.insert(*guild);
                }
            }
            Note::Left(guild) => {
                known.left.insert(*guild);
            }
            Note::Handled(guild) => {
                // Not when the bot is in it again.
                if known.left.contains(guild) {
                    known.stored.remove(guild);
                    self.change(part_of(*guild), &[], &[*guild]).await?;
                    known.left.remove(guild);
                }
            }
            Note::Listed {
                shard,
                total,
                guilds,
            } => {
                for part in 0..PARTS {
                    let listed: Vec<_> = guilds
                        .iter()
                        .copied()
                        .filter(|guild| part_of(*guild) == part)
                        .collect();
                    let (before, _) = self.read(part).await?;
                    let missing = before.into_iter().filter(|_| !stopping).filter(|guild| {
                        guild.shard_id(*total) == *shard && !guilds.contains(guild)
                    });
                    for guild in missing {
                        // Those the handlers were told of in this run are
                        // not reported again before the next start.
                        if !known.left.contains(&guild)
                            && self.confirms(guild).await
                            && self.report(*shard, guild).await
                        {
                            known.left.insert(guild);
                        }
                    }
                    known.left.retain(|guild| !guilds.contains(guild));
                    self.change(part, &listed, &[]).await?;
                    known.stored.extend(listed);
                }
            }
        }
        Ok(())
    }

    /// Whether Discord says that the bot is not in `guild`.
    // discord: developers/resources/user.mdx, "Get Current User Guilds":
    // the guilds after an ID, in the order of their IDs. It answers for a
    // guild the bot is not in too, without an invalid request.
    async fn confirms(&self, guild: GuildId) -> bool {
        let mut request = self.http.api().list_my_guilds().limit(1);
        if let Some(before) = GuildId::new(guild.get() - 1) {
            request = request.after(before);
        }
        // Bots with sharding for large bots must name the part to look in.
        if let Some(parts) = NonZeroU32::new(self.max_concurrency).filter(|parts| parts.get() > 1) {
            request = request.shard(guild.shard_id(parts).into());
        }
        let answer: Result<_, HttpError> = request.await;
        match answer {
            Ok(guilds) => guilds.iter().all(|found| found.id != guild),
            Err(error) => {
                tracing::warn!(
                    %error, %guild,
                    "could not check whether the bot is still in a server; it is checked again \
                     at the next start"
                );
                false
            }
        }
    }

    /// Tells the handlers that the bot is not in `guild` any more. `false`
    /// when they had no room for it all the time.
    async fn report(&self, shard: u32, guild: GuildId) -> bool {
        tracing::info!(%guild, "the bot left a server while it was offline");
        let notice = Payload::Lifecycle(Lifecycle::GuildLeft { guild_id: guild });
        let mut envelope = Envelope::new(shard, self.clock.mono(), notice);
        for _ in 0..ATTEMPTS {
            match self.dispatch.try_dispatch(envelope) {
                Ok(()) => return true,
                Err(Overflow(refused)) => envelope = refused,
            }
            self.clock.sleep(PAUSE).await;
        }
        false
    }

    fn key(&self, part: u64) -> String {
        format!("rda:guilds:{}:{part}", self.application)
    }

    /// The stored guilds of `part`, and the version of the entry.
    async fn read(&self, part: u64) -> Result<(BTreeSet<GuildId>, Expect)> {
        Ok(match self.store.kv().get(&self.key(part)).await? {
            Some(entry) => (decode(&entry.value), Expect::Version(entry.version)),
            None => (BTreeSet::new(), Expect::Absent),
        })
    }

    /// Adds and removes stored guilds of `part`.
    async fn change(&self, part: u64, add: &[GuildId], remove: &[GuildId]) -> Result {
        let mut attempt = 0;
        loop {
            let (before, version) = self.read(part).await?;
            let mut guilds = before.clone();
            guilds.extend(add);
            guilds.retain(|guild| !remove.contains(guild));
            if guilds == before {
                return Ok(());
            }
            let key = self.key(part);
            let kv = self.store.kv();
            let saved = kv.put(&key, encode(&guilds), None, version).await;
            match saved {
                Err(error) if error.is_conflict() && attempt < ATTEMPTS => attempt += 1,
                saved => return saved.map(drop).map_err(Into::into),
            }
        }
    }
}

fn warn_of(done: Result) {
    if let Err(error) = done {
        tracing::warn!(
            %error,
            "the servers the bot is in could not be stored; one it leaves while it is offline \
             may not be noticed"
        );
    }
}

/// The entry of the store that `guild` is in.
fn part_of(guild: GuildId) -> u64 {
    // discord: developers/reference.mdx, "Snowflake ID Format": the time is
    // above the low 22 bits.
    (guild.get() >> 22) % PARTS
}

fn encode(guilds: &BTreeSet<GuildId>) -> Vec<u8> {
    let ids: Vec<_> = guilds.iter().map(ToString::to_string).collect();
    ids.join(",").into_bytes()
}

fn decode(bytes: &[u8]) -> BTreeSet<GuildId> {
    let text = String::from_utf8_lossy(bytes);
    text.split(',').filter_map(|id| id.parse().ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_guilds_are_read_back() {
        let ids = |ids: &[u64]| -> BTreeSet<_> {
            ids.iter().filter_map(|id| GuildId::new(*id)).collect()
        };
        for guilds in [
            ids(&[]),
            ids(&[7]),
            ids(&[u64::MAX, 7, 80_351_110_224_678_912]),
        ] {
            assert_eq!(decode(&encode(&guilds)), guilds);
        }
        assert_eq!(decode(b"1,x,,3"), ids(&[1, 3]));
    }
}
