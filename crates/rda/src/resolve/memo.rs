//! [`RestMemo`]: guilds and channels the resolver fetched over REST, kept
//! for a short while.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::guild::Guild;
use rda_model::id::{ChannelId, GuildId};

use super::Place;

/// Guilds, channels and threads that a [`Resolver`](super::Resolver)
/// fetched over REST, remembered for a short time so that repeated
/// lookups of data the local cache does not hold do not each cost a
/// request.
///
/// The local cache only keeps the guilds it receives over the gateway. A
/// bot without the `GUILDS` intent, an HTTP-mode bot, a client with the
/// cache turned off, or a guild policy that skips guild structure leaves
/// [`Resolver::guild`](super::Resolver::guild),
/// [`Resolver::channel`](super::Resolver::channel) and
/// [`Resolver::permissions_in`](super::Resolver::permissions_in) with
/// nothing local to answer from; without this memo every call would be a
/// `GET /guilds/{id}` or `GET /channels/{id}`. The memo sits after the
/// local cache and the external store and before REST: it is only asked
/// when neither of them has the value, and only REST answers are put in
/// it.
///
/// # Staleness
///
/// A remembered value can be as old as the memo's [`ttl`](Self::ttl)
/// (10 seconds by default), and permissions computed from it can be that
/// old too. When the gateway runs, the client also forgets a value as
/// soon as an event changes it: `GUILD_UPDATE`, `GUILD_ROLE_CREATE`,
/// `GUILD_ROLE_UPDATE`, `GUILD_ROLE_DELETE` and `GUILD_DELETE` for a
/// guild (and its channels, for `GUILD_DELETE`), `CHANNEL_UPDATE`,
/// `CHANNEL_DELETE`, `THREAD_UPDATE` and `THREAD_DELETE` for a channel or
/// thread. Those events need the `GUILDS` intent; without it (and in HTTP
/// mode, which has no gateway) the time limit is the only bound. A REST
/// answer that was in flight while such an event arrived is not
/// remembered, so it cannot bring the old value back.
///
/// For a check that must see the latest state, ask Discord directly
/// through the REST client instead, or give the client a memo with a
/// [`ttl`](Self::ttl) of zero ([`disabled`](Self::disabled)).
///
/// # Size
///
/// At most [`capacity`](Self::capacity) guilds and as many channels are
/// kept (1000 each by default). When the memo is full, expired values go
/// first, then the value closest to expiring.
///
/// # Sharing
///
/// The client keeps one memo for all handler contexts; give it another
/// with `resolver_memo` on the client builder, the HTTP-mode builder or
/// the router. A resolver built by hand with
/// [`Resolver::new`](super::Resolver::new) has a default memo of its own,
/// shared by its clones; pass one with
/// [`Resolver::memo`](super::Resolver::memo) to share it with others.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use rda::resolve::RestMemo;
///
/// // Keep REST answers for 3 seconds, at most 200 guilds and 200 channels.
/// let memo = RestMemo::new(Duration::from_secs(3), 200);
/// assert_eq!(memo.ttl(), Duration::from_secs(3));
///
/// // Never remember anything: every lookup the cache cannot answer asks
/// // Discord.
/// assert_eq!(RestMemo::disabled().capacity(), 0);
/// ```
pub struct RestMemo {
    ttl: Duration,
    capacity: usize,
    inner: Mutex<Inner>,
}

/// The remembered values. `generation` grows with every invalidation, so
/// a fetch that started before one can tell that its answer may be old.
#[derive(Default)]
struct Inner {
    generation: u64,
    guilds: HashMap<GuildId, Entry<Arc<Guild>>>,
    places: HashMap<ChannelId, Entry<Place>>,
}

struct Entry<T> {
    value: T,
    expires: Mono,
}

/// Where a REST fetch started, from [`RestMemo::start`]: the memo
/// generation then.
#[derive(Clone, Copy)]
pub(super) struct Ticket(u64);

impl RestMemo {
    /// The default time a value is kept.
    pub const DEFAULT_TTL: Duration = Duration::from_secs(10);

    /// The default number of guilds (and of channels) kept.
    pub const DEFAULT_CAPACITY: usize = 1000;

    /// A memo that keeps each REST answer for `ttl`, and at most
    /// `capacity` guilds and `capacity` channels or threads. A zero `ttl`
    /// or `capacity` keeps nothing.
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            ttl,
            capacity,
            inner: Mutex::default(),
        }
    }

    /// A memo that keeps nothing: every lookup the local cache and the
    /// external store cannot answer is a REST request.
    pub fn disabled() -> Self {
        Self::new(Duration::ZERO, 0)
    }

    /// How long a REST answer is kept.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// How many guilds, and how many channels or threads, are kept at
    /// most.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Forgets guild `guild` and the channels and threads of it.
    pub fn forget_guild(&self, guild: GuildId) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.guilds.remove(&guild);
        inner
            .places
            .retain(|_, entry| entry.value.guild_id() != guild);
    }

    /// Forgets guild `guild` itself (its metadata and roles), keeping its
    /// channels and threads.
    pub fn forget_guild_structure(&self, guild: GuildId) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.guilds.remove(&guild);
    }

    /// Forgets channel or thread `channel`.
    pub fn forget_channel(&self, channel: ChannelId) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.places.remove(&channel);
    }

    /// Forgets everything.
    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.guilds.clear();
        inner.places.clear();
    }

    /// The remembered guild `guild`, unless it expired by `now`.
    pub(super) fn guild(&self, guild: GuildId, now: Mono) -> Option<Arc<Guild>> {
        live(&self.lock().guilds, &guild, now).cloned()
    }

    /// The remembered channel or thread `channel`, unless it expired by
    /// `now`.
    pub(super) fn place(&self, channel: ChannelId, now: Mono) -> Option<Place> {
        live(&self.lock().places, &channel, now).cloned()
    }

    /// Marks the start of a REST fetch whose answer may be remembered.
    pub(super) fn start(&self) -> Ticket {
        Ticket(self.lock().generation)
    }

    /// Remembers `found`, fetched since `ticket`, unless something was
    /// forgotten in the meantime.
    pub(super) fn remember_guild(&self, ticket: Ticket, found: Arc<Guild>, now: Mono) {
        let id = found.id;
        self.remember(ticket, now, |inner| &mut inner.guilds, id, found);
    }

    /// Remembers `found`, fetched since `ticket`, unless something was
    /// forgotten in the meantime.
    pub(super) fn remember_place(
        &self,
        ticket: Ticket,
        channel: ChannelId,
        found: Place,
        now: Mono,
    ) {
        self.remember(ticket, now, |inner| &mut inner.places, channel, found);
    }

    fn remember<K: Eq + Hash + Copy, T>(
        &self,
        ticket: Ticket,
        now: Mono,
        map: impl FnOnce(&mut Inner) -> &mut HashMap<K, Entry<T>>,
        key: K,
        value: T,
    ) {
        if self.ttl.is_zero() || self.capacity == 0 {
            return;
        }
        let mut inner = self.lock();
        if inner.generation != ticket.0 {
            // An event changed something while the request was in flight;
            // the answer may predate it.
            return;
        }
        let map = map(&mut inner);
        if map.len() >= self.capacity && !map.contains_key(&key) {
            map.retain(|_, entry| entry.expires > now);
        }
        if map.len() >= self.capacity
            && !map.contains_key(&key)
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, entry)| entry.expires)
                .map(|(key, _)| *key)
        {
            map.remove(&oldest);
        }
        map.insert(
            key,
            Entry {
                value,
                expires: now.saturating_add(self.ttl),
            },
        );
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The value under `key`, unless it expired by `now`.
fn live<'a, K: Eq + Hash, T>(map: &'a HashMap<K, Entry<T>>, key: &K, now: Mono) -> Option<&'a T> {
    map.get(key)
        .filter(|entry| entry.expires > now)
        .map(|entry| &entry.value)
}

impl Default for RestMemo {
    /// Keeps REST answers for [`DEFAULT_TTL`](Self::DEFAULT_TTL), at most
    /// [`DEFAULT_CAPACITY`](Self::DEFAULT_CAPACITY) of each kind.
    fn default() -> Self {
        Self::new(Self::DEFAULT_TTL, Self::DEFAULT_CAPACITY)
    }
}

impl fmt::Debug for RestMemo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.lock();
        f.debug_struct("RestMemo")
            .field("ttl", &self.ttl)
            .field("capacity", &self.capacity)
            .field("guilds", &inner.guilds.len())
            .field("channels", &inner.places.len())
            .finish()
    }
}

/// A [`Dispatch`] that makes the client's [`RestMemo`] forget what a
/// gateway event changed, before handing the event on.
///
/// [`Dispatch`]: rda_gateway::dispatch::Dispatch
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) struct MemoInvalidation {
    pub(crate) memo: Arc<RestMemo>,
    pub(crate) inner: Arc<dyn rda_gateway::dispatch::Dispatch>,
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
impl rda_gateway::dispatch::Dispatch for MemoInvalidation {
    fn try_dispatch(
        &self,
        envelope: rda_gateway::dispatch::Envelope,
    ) -> std::result::Result<(), rda_gateway::dispatch::Overflow> {
        if let rda_gateway::dispatch::Payload::Event(event) = &envelope.payload {
            forget_changed(&self.memo, event);
        }
        self.inner.try_dispatch(envelope)
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

/// Forgets what `event` changes. An event offered again after an overflow
/// forgets again, which changes nothing.
// discord: developers/events/gateway-events.mdx, "Guild Update", "Guild
// Role Create/Update/Delete", "Guild Delete", "Channel Update/Delete",
// "Thread Update/Delete": sent when the guild, a role, a channel or a
// thread changes or goes away (with the GUILDS intent).
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) fn forget_changed(memo: &RestMemo, event: &rda_model::gateway::DispatchEvent) {
    use rda_model::gateway::DispatchEvent;

    match event {
        DispatchEvent::GuildUpdate(guild) => memo.forget_guild_structure(guild.id),
        DispatchEvent::GuildRoleCreate(role) | DispatchEvent::GuildRoleUpdate(role) => {
            memo.forget_guild_structure(role.guild_id);
        }
        DispatchEvent::GuildRoleDelete(role) => memo.forget_guild_structure(role.guild_id),
        DispatchEvent::GuildDelete(guild) => memo.forget_guild(guild.id),
        DispatchEvent::ChannelUpdate(channel) | DispatchEvent::ChannelDelete(channel) => {
            if let Some(id) = channel.id() {
                memo.forget_channel(id);
            }
        }
        DispatchEvent::ThreadUpdate(thread) => memo.forget_channel(thread.id),
        DispatchEvent::ThreadDelete(thread) => memo.forget_channel(thread.id),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");

    fn guild(id: u64) -> Arc<Guild> {
        let json = FIXTURE.replacen("197038439483310086", &id.to_string(), 1);
        Arc::new(rda_model::json::from_slice(&mut json.into_bytes()).unwrap())
    }

    fn id(id: u64) -> GuildId {
        GuildId::new(id).unwrap()
    }

    fn at(secs: u64) -> Mono {
        Mono::from_nanos(secs * 1_000_000_000)
    }

    #[test]
    fn an_answer_fetched_across_an_invalidation_is_not_kept() {
        let memo = RestMemo::default();
        let ticket = memo.start();
        memo.forget_guild_structure(id(1));
        memo.remember_guild(ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_none());

        let ticket = memo.start();
        memo.remember_guild(ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(9)).is_some());
        assert!(memo.guild(id(1), at(10)).is_none(), "expired");
    }

    #[test]
    fn a_full_memo_drops_the_value_closest_to_expiring() {
        let memo = RestMemo::new(Duration::from_secs(10), 2);
        memo.remember_guild(memo.start(), guild(1), at(0));
        memo.remember_guild(memo.start(), guild(2), at(1));
        memo.remember_guild(memo.start(), guild(3), at(2));
        assert!(memo.guild(id(1), at(2)).is_none());
        assert!(memo.guild(id(2), at(2)).is_some());
        assert!(memo.guild(id(3), at(2)).is_some());
    }
}
