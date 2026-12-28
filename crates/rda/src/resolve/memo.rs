//! [`RestMemo`]: guilds and channels the resolver fetched over REST, kept
//! for a short while.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::guild::Guild;
use rda_model::id::{ChannelId, GuildId, UserId};

use super::AnyChannel;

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
/// `GUILD_ROLE_UPDATE`, `GUILD_ROLE_DELETE`, `GUILD_EMOJIS_UPDATE`,
/// `GUILD_STICKERS_UPDATE` and `GUILD_DELETE` for a guild (and its
/// channels, for `GUILD_DELETE`), `CHANNEL_UPDATE`, `CHANNEL_DELETE`,
/// `THREAD_UPDATE` and `THREAD_DELETE` for a channel or thread. Those
/// events need the `GUILDS` intent, and the ones about emojis and stickers
/// `GUILD_EXPRESSIONS`; without it (and in HTTP mode, which has no gateway)
/// the time limit is the only bound. A REST
/// answer that was in flight while such an event changed the same guild or
/// channel is not remembered, so it cannot bring the old value back.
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
/// [`Resolver::memo`](super::Resolver::memo) to share it with others of the
/// same bot (it also remembers the bot's own user ID).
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

/// How many invalidations are kept to compare with the requests on their
/// way. A request that takes longer than this many is not remembered.
const RECENT: usize = 1024;

/// What an invalidation concerned.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Forgotten {
    /// A guild itself, not its channels.
    Guild(GuildId),
    /// A guild with all its channels and threads.
    WholeGuild(GuildId),
    /// A channel or thread.
    Place(ChannelId),
}

/// What a REST fetch asks for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Fetching {
    /// A guild with its roles, emojis and stickers.
    Guild(GuildId),
    /// A channel or thread.
    Place(ChannelId),
}

/// The remembered values, and what was forgotten lately, so that a fetch
/// can tell whether its answer may be older than a change of the same
/// thing.
#[derive(Default)]
struct Inner {
    /// How many invalidations there were.
    generation: u64,
    /// The latest ones, each with the generation it made, oldest first.
    recent: VecDeque<(u64, Forgotten)>,
    /// Up to this generation, `recent` does not tell what was forgotten.
    unknown_until: u64,
    /// The fetches on their way, each with the generation at the start of
    /// the oldest one.
    fetching: HashMap<Fetching, Weak<u64>>,
    guilds: HashMap<GuildId, Entry<Arc<Guild>>>,
    places: HashMap<ChannelId, Entry<AnyChannel>>,
    /// The bot's own user ID, which never changes.
    bot: Option<UserId>,
}

impl Inner {
    /// Notes that `what` was forgotten.
    fn forgot(&mut self, what: Forgotten) {
        self.generation += 1;
        self.recent.push_back((self.generation, what));
        if self.recent.len() > RECENT
            && let Some((generation, _)) = self.recent.pop_front()
        {
            self.unknown_until = generation;
        }
    }

    /// Whether something that `concerns` a value was forgotten since
    /// `ticket`.
    fn forgotten_since(&self, ticket: &Ticket, concerns: impl Fn(Forgotten) -> bool) -> bool {
        *ticket.0 < self.unknown_until
            || self
                .recent
                .iter()
                .rev()
                .take_while(|(generation, _)| *generation > *ticket.0)
                .any(|(_, what)| concerns(*what))
    }
}

struct Entry<T> {
    value: T,
    expires: Mono,
}

/// How old the answer to a REST fetch can be, from [`RestMemo::start`]: the
/// generation of the memo when the fetch started, or when an older one for
/// the same thing did that was still on its way. Hold it until the answer is
/// remembered.
pub(super) struct Ticket(Arc<u64>);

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
        inner.forgot(Forgotten::WholeGuild(guild));
        inner.guilds.remove(&guild);
        inner
            .places
            .retain(|_, entry| entry.value.guild_id() != guild);
    }

    /// Forgets guild `guild` itself (its metadata, roles, emojis and
    /// stickers), keeping its channels and threads.
    pub fn forget_guild_structure(&self, guild: GuildId) {
        let mut inner = self.lock();
        inner.forgot(Forgotten::Guild(guild));
        inner.guilds.remove(&guild);
    }

    /// Forgets channel or thread `channel`.
    pub fn forget_channel(&self, channel: ChannelId) {
        let mut inner = self.lock();
        inner.forgot(Forgotten::Place(channel));
        inner.places.remove(&channel);
    }

    /// Forgets everything.
    pub fn clear(&self) {
        let mut inner = self.lock();
        inner.generation += 1;
        inner.unknown_until = inner.generation;
        inner.recent.clear();
        inner.guilds.clear();
        inner.places.clear();
    }

    /// The remembered guild `guild`, unless it expired by `now`.
    pub(super) fn guild(&self, guild: GuildId, now: Mono) -> Option<Arc<Guild>> {
        live(&self.lock().guilds, &guild, now).cloned()
    }

    /// The remembered channel or thread `channel`, unless it expired by
    /// `now`.
    pub(super) fn place(&self, channel: ChannelId, now: Mono) -> Option<AnyChannel> {
        live(&self.lock().places, &channel, now).cloned()
    }

    /// The bot's own user ID, once it was asked for.
    pub(super) fn bot(&self) -> Option<UserId> {
        self.lock().bot
    }

    /// Remembers the bot's own user ID for good.
    pub(super) fn remember_bot(&self, bot: UserId) {
        self.lock().bot = Some(bot);
    }

    /// Marks the start of a REST fetch of `what`, whose answer may be
    /// remembered.
    ///
    /// The REST client answers identical requests with one: a fetch that
    /// starts while another is on its way gets the answer to the older
    /// request, which can predate a change that the new fetch came after. So
    /// it gets the older one's ticket.
    pub(super) fn start(&self, what: Fetching) -> Ticket {
        let mut inner = self.lock();
        if let Some(older) = inner.fetching.get(&what).and_then(Weak::upgrade) {
            return Ticket(older);
        }
        let started = Arc::new(inner.generation);
        inner.fetching.retain(|_, fetch| fetch.strong_count() > 0);
        inner.fetching.insert(what, Arc::downgrade(&started));
        Ticket(started)
    }

    /// Remembers `found`, fetched since `ticket`, unless the guild was
    /// forgotten in the meantime.
    pub(super) fn remember_guild(&self, ticket: &Ticket, found: Arc<Guild>, now: Mono) {
        let id = found.id;
        let concerns =
            |what: Forgotten| what == Forgotten::Guild(id) || what == Forgotten::WholeGuild(id);
        self.remember(ticket, concerns, now, |inner| &mut inner.guilds, id, found);
    }

    /// Remembers `found`, fetched since `ticket`, unless the channel or
    /// its whole guild was forgotten in the meantime.
    pub(super) fn remember_place(
        &self,
        ticket: &Ticket,
        channel: ChannelId,
        found: AnyChannel,
        now: Mono,
    ) {
        let guild = found.guild_id();
        let concerns = |what: Forgotten| {
            what == Forgotten::Place(channel) || what == Forgotten::WholeGuild(guild)
        };
        self.remember(
            ticket,
            concerns,
            now,
            |inner| &mut inner.places,
            channel,
            found,
        );
    }

    fn remember<K: Eq + Hash + Copy, T>(
        &self,
        ticket: &Ticket,
        concerns: impl Fn(Forgotten) -> bool,
        now: Mono,
        map: impl FnOnce(&mut Inner) -> &mut HashMap<K, Entry<T>>,
        key: K,
        value: T,
    ) {
        if self.ttl.is_zero() || self.capacity == 0 {
            return;
        }
        let mut inner = self.lock();
        if inner.forgotten_since(ticket, concerns) {
            // An event changed it while the request was in flight; the
            // answer may predate that.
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
// thread changes or goes away (with the GUILDS intent); "Guild Emojis
// Update", "Guild Stickers Update" (with the GUILD_EXPRESSIONS intent).
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) fn forget_changed(memo: &RestMemo, event: &rda_model::gateway::DispatchEvent) {
    use rda_model::gateway::DispatchEvent;

    match event {
        DispatchEvent::GuildUpdate(guild) => memo.forget_guild_structure(guild.id),
        DispatchEvent::GuildRoleCreate(role) | DispatchEvent::GuildRoleUpdate(role) => {
            memo.forget_guild_structure(role.guild_id);
        }
        DispatchEvent::GuildRoleDelete(role) => memo.forget_guild_structure(role.guild_id),
        DispatchEvent::GuildEmojisUpdate(emojis) => memo.forget_guild_structure(emojis.guild_id),
        DispatchEvent::GuildStickersUpdate(stickers) => {
            memo.forget_guild_structure(stickers.guild_id);
        }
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

    /// A channel of guild `guild`.
    fn place(guild: u64) -> AnyChannel {
        let json = format!(
            r#"{{"id":"41771983423143937","guild_id":"{guild}","name":"general","type":0,"position":0,"permission_overwrites":[]}}"#
        );
        AnyChannel::Guild(Arc::new(
            rda_model::json::from_slice(&mut json.into_bytes()).unwrap(),
        ))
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
        let ticket = memo.start(Fetching::Guild(id(1)));
        memo.forget_guild_structure(id(1));
        memo.remember_guild(&ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_none());

        drop(ticket);
        let ticket = memo.start(Fetching::Guild(id(1)));
        memo.remember_guild(&ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(9)).is_some());
        assert!(memo.guild(id(1), at(10)).is_none(), "expired");
    }

    #[test]
    fn a_fetch_that_joins_an_older_one_counts_as_old() {
        let memo = RestMemo::default();
        let first = memo.start(Fetching::Guild(id(1)));
        memo.forget_guild_structure(id(1));
        // The answer to the first request, sent before the change, is the
        // second fetch's answer too.
        let second = memo.start(Fetching::Guild(id(1)));
        memo.remember_guild(&first, guild(1), at(0));
        drop(first);
        memo.remember_guild(&second, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_none());
        drop(second);

        let third = memo.start(Fetching::Guild(id(1)));
        memo.remember_guild(&third, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_some());
    }

    #[test]
    fn a_fetch_does_not_age_one_of_something_else() {
        let memo = RestMemo::default();
        let _other = memo.start(Fetching::Guild(id(2)));
        memo.forget_guild_structure(id(1));
        let ticket = memo.start(Fetching::Guild(id(1)));
        memo.remember_guild(&ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_some());
    }

    #[test]
    fn an_answer_is_kept_when_events_change_other_guilds_and_channels() {
        let memo = RestMemo::default();
        let ticket = memo.start(Fetching::Guild(id(1)));
        // What a large bot sees while one request is on its way.
        for other in 2..100 {
            memo.forget_guild_structure(id(other));
            memo.forget_guild(id(other));
            memo.forget_channel(ChannelId::new(other).unwrap());
        }
        memo.remember_guild(&ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_some());

        let channel = ChannelId::new(41_771_983_423_143_937).unwrap();
        let ticket = memo.start(Fetching::Place(channel));
        memo.forget_channel(ChannelId::new(2).unwrap());
        // The guild's name or roles say nothing about the channel.
        memo.forget_guild_structure(place(1).guild_id());
        memo.remember_place(&ticket, channel, place(1), at(0));
        assert!(memo.place(channel, at(0)).is_some());
    }

    #[test]
    fn an_answer_is_refused_when_its_guild_or_channel_went_meanwhile() {
        let memo = RestMemo::default();
        let channel = ChannelId::new(41_771_983_423_143_937).unwrap();
        let forget: [fn(&RestMemo, ChannelId); 3] = [
            |memo, channel| memo.forget_channel(channel),
            |memo, _| memo.forget_guild(id(1)),
            |memo, _| memo.clear(),
        ];
        for forget in forget {
            let ticket = memo.start(Fetching::Place(channel));
            forget(&memo, channel);
            memo.forget_channel(ChannelId::new(2).unwrap());
            memo.remember_place(&ticket, channel, place(1), at(0));
            assert!(memo.place(channel, at(0)).is_none());
        }
    }

    #[test]
    fn an_answer_older_than_the_record_of_changes_is_refused() {
        let memo = RestMemo::default();
        let ticket = memo.start(Fetching::Guild(id(1)));
        memo.forget_guild_structure(id(1));
        for other in 2..5000 {
            memo.forget_guild_structure(id(other));
        }
        memo.remember_guild(&ticket, guild(1), at(0));
        assert!(memo.guild(id(1), at(0)).is_none());
    }

    #[test]
    fn a_full_memo_drops_the_value_closest_to_expiring() {
        let memo = RestMemo::new(Duration::from_secs(10), 2);
        memo.remember_guild(&memo.start(Fetching::Guild(id(1))), guild(1), at(0));
        memo.remember_guild(&memo.start(Fetching::Guild(id(2))), guild(2), at(1));
        memo.remember_guild(&memo.start(Fetching::Guild(id(3))), guild(3), at(2));
        assert!(memo.guild(id(1), at(2)).is_none());
        assert!(memo.guild(id(2), at(2)).is_some());
        assert!(memo.guild(id(3), at(2)).is_some());
    }
}
