//! Cooldowns: how often a command may be used.
//!
//! A [`Cooldown`] allows `uses` uses at once for each key and gives one use
//! back every `period / uses`: per user, per member (user in one server),
//! per channel, per server or once for everyone. On a command it is set with
//! the `cooldown` key:
//!
//! ```ignore
//! #[rda::command(cooldown = per_user(secs(10)))]          // once per 10 s
//! #[rda::command(cooldown = per_guild(mins(1)).uses(3))]  // 3, then one per 20 s
//! ```
//!
//! So over a long time a key gets `uses` uses per `period`, but the first
//! period can hold almost twice as many: with 3 uses per 24 hours, three at
//! once, one more after 8 hours and another after 16. It is not a count that
//! starts again at a fixed time, such as at midnight.
//!
//! The limit can depend on who uses the command
//! ([`limit_by`](Cooldown::limit_by)), and the bot's owners can be left out
//! ([`owners_exempt`](Cooldown::owners_exempt)).
//!
//! A use that comes too early fails with a user error of kind
//! [`ErrorKind::Cooldown`](crate::error::ErrorKind::Cooldown) saying how
//! long to wait. Checks run first, so a use a check rejects costs nothing.
//!
//! The algorithm is GCRA (the generic cell rate algorithm): each key keeps
//! a single "theoretical arrival time", and uses are spread evenly over
//! the period with a burst of `uses`. It is exact within one process;
//! several processes each keep their own counts.
//!
//! # Shared cooldowns
//!
//! A bot of several processes counts a use where it lands: DMs on shard
//! 0, guild traffic on the process that owns the guild's shard, and HTTP
//! interactions on any replica. A cooldown that must hold across them is
//! made [`shared`](Cooldown::shared): it is counted in the client's
//! [store](crate::store::Store) (Redis, Postgres) instead of in memory.
//!
//! ```ignore
//! #[rda::command(cooldown = per_user(hours(24)).shared())]  // once a day, bot-wide
//! ```
//!
//! A shared cooldown keeps one key-value entry per key that expires when
//! the key's allowance is full again, so idle keys take no space. It costs
//! two or three round trips to the store per use (read, store time,
//! compare-and-set) and uses the store's clock, so processes with skewed
//! clocks agree. When the store cannot be reached, or the client has none,
//! the use is counted in this process instead and a warning is logged:
//! the cooldown still holds per process.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::panic::AssertUnwindSafe;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_base::time::Mono;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_store::{Expect, Kv, StoreError};

use super::ctx::Ctx;

/// How long between sweeps of keys whose cooldown has run out.
const SWEEP_EVERY: Duration = Duration::from_secs(30);

/// What a [`Cooldown`] counts uses by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CooldownScope {
    /// One count for everyone.
    Global,
    /// One count per user, everywhere.
    User,
    /// One count per user in each server; per user in DMs.
    Member,
    /// One count per channel; per user when there is no channel.
    Channel,
    /// One count per server; per user in DMs.
    Guild,
}

/// Where a [`Cooldown`] counts its uses; see
/// [shared cooldowns](self#shared-cooldowns).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CooldownStore {
    /// In this process's memory: exact and free, but each process of a
    /// bot keeps its own counts. The default.
    #[default]
    Local,
    /// In the client's store, shared by every process that uses it.
    Shared,
}

/// The thing a use is counted against: see [`Cooldown::key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CooldownKey {
    /// Everyone.
    Global,
    /// One user.
    User(UserId),
    /// One user in one server.
    Member(GuildId, UserId),
    /// One channel.
    Channel(ChannelId),
    /// One server.
    Guild(GuildId),
    /// Anything else with a number of its own, such as a role or a
    /// category. No [`CooldownScope`] makes it: pass it to
    /// [`Ctx::check_cooldown_for`](super::ctx::Ctx::check_cooldown_for) or
    /// [`Cooldown::check`].
    Custom(u64),
}

/// The limit one use is held to, from the function given to
/// [`Cooldown::limit_by`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CooldownLimit {
    /// The cooldown's own period and uses.
    #[default]
    Usual,
    /// No limit: the use is allowed and not counted.
    Exempt,
    /// Another limit than the cooldown's own.
    Rate {
        /// The uses allowed at once, given back one by one over the period;
        /// zero counts as one.
        uses: u32,
        /// The period.
        period: Duration,
    },
}

impl CooldownLimit {
    /// One use per `period`.
    pub fn every(period: Duration) -> Self {
        Self::Rate { uses: 1, period }
    }
}

/// A period and the uses allowed in it.
#[derive(Clone, Copy)]
struct Rate {
    period: Duration,
    uses: NonZeroU32,
}

impl Rate {
    /// How far one use moves the next arrival.
    fn interval(self) -> Duration {
        self.period / self.uses.get()
    }

    /// How far ahead of now the next arrival may be: the burst.
    fn tolerance(self) -> Duration {
        self.period.saturating_sub(self.interval())
    }
}

/// What a use is held to, once it is known who makes it.
#[derive(Clone, Copy)]
pub(crate) struct Held(Rate);

type Choose = dyn Fn(Ctx) -> BoxFuture<'static, crate::Result<CooldownLimit>> + Send + Sync;

/// A limit of `uses` uses at once for each key, of which one comes back
/// every `period / uses`. See the [module documentation](self).
///
/// # Examples
///
/// ```
/// use rda::interaction::cooldown::{Cooldown, CooldownKey};
/// use rda::time::{Mono, secs};
/// use rda::model::id::UserId;
///
/// let cooldown = Cooldown::per_user(secs(10)).uses(2);
/// let key = CooldownKey::User(UserId::new(1).unwrap());
/// let start = Mono::ZERO;
/// assert!(cooldown.check(key, start).is_ok());
/// assert!(cooldown.check(key, start).is_ok(), "a burst of two");
/// assert_eq!(cooldown.check(key, start), Err(secs(5)), "one use per 5 s after that");
/// assert!(cooldown.check(key, start.saturating_add(secs(5))).is_ok());
/// ```
pub struct Cooldown {
    scope: CooldownScope,
    period: Duration,
    uses: NonZeroU32,
    store: CooldownStore,
    name: Option<Box<str>>,
    owners_exempt: bool,
    /// Only called, never changed: a panic in it leaves nothing broken.
    choose: Option<AssertUnwindSafe<Box<Choose>>>,
    /// Whether falling back to the local count was logged as a warning.
    warned: std::sync::atomic::AtomicBool,
    keys: Mutex<Keys>,
}

#[derive(Default)]
struct Keys {
    /// The theoretical arrival time of each key's next use.
    arrivals: HashMap<CooldownKey, Mono>,
    last_sweep: Mono,
}

impl Cooldown {
    fn new(scope: CooldownScope, period: Duration) -> Self {
        Self {
            scope,
            period,
            uses: NonZeroU32::MIN,
            store: CooldownStore::Local,
            name: None,
            owners_exempt: false,
            choose: None,
            warned: std::sync::atomic::AtomicBool::new(false),
            keys: Mutex::default(),
        }
    }

    /// One use per `period` for everyone together.
    pub fn global(period: Duration) -> Self {
        Self::new(CooldownScope::Global, period)
    }

    /// One use per `period` for each user.
    pub fn per_user(period: Duration) -> Self {
        Self::new(CooldownScope::User, period)
    }

    /// One use per `period` for each user in each server (per user in
    /// DMs).
    pub fn per_member(period: Duration) -> Self {
        Self::new(CooldownScope::Member, period)
    }

    /// One use per `period` in each channel.
    pub fn per_channel(period: Duration) -> Self {
        Self::new(CooldownScope::Channel, period)
    }

    /// One use per `period` in each server (per user in DMs).
    pub fn per_guild(period: Duration) -> Self {
        Self::new(CooldownScope::Guild, period)
    }

    /// Allows `uses` uses per period instead of one: up to `uses` at once,
    /// then one every `period / uses`. Zero counts as one.
    #[must_use]
    pub fn uses(mut self, uses: u32) -> Self {
        self.uses = NonZeroU32::new(uses).unwrap_or(NonZeroU32::MIN);
        self
    }

    /// Counts uses in the client's store, so every process of the bot
    /// shares them; the same as
    /// [`store`](Self::store)`(CooldownStore::Shared)`. See
    /// [shared cooldowns](self#shared-cooldowns).
    #[must_use]
    pub fn shared(self) -> Self {
        self.store(CooldownStore::Shared)
    }

    /// Sets where uses are counted (default [`CooldownStore::Local`]).
    #[must_use]
    pub fn store(mut self, store: CooldownStore) -> Self {
        self.store = store;
        self
    }

    /// Names the cooldown's entries in the store. A shared cooldown on a
    /// command is named after the command by default; name a cooldown
    /// checked by hand, or give two commands the same name to share one
    /// count. Names are part of store keys: keep them stable.
    #[must_use]
    pub fn named(mut self, name: impl Into<Box<str>>) -> Self {
        self.set_name(name);
        self
    }

    /// [`named`](Self::named) for a cooldown that stays where it is.
    pub(crate) fn set_name(&mut self, name: impl Into<Box<str>>) {
        self.name = Some(name.into());
    }

    /// Lets the bot's owners (those `owners_only` commands allow) use it
    /// without a limit; their uses are not counted.
    ///
    /// Like [`limit_by`](Self::limit_by), this holds where the user is
    /// known: for the cooldown of a command and in
    /// [`Ctx::check_cooldown`].
    #[must_use]
    pub fn owners_exempt(mut self) -> Self {
        self.owners_exempt = true;
        self
    }

    /// Asks `choose` for the limit of each use, for example a shorter one
    /// for premium users. The scope stays the cooldown's own.
    ///
    /// The uses of a key stay counted when its limit changes, so a wait that
    /// is already running is not cut short: a user who buys premium waits
    /// the old one out, unless it is [reset](Ctx::reset_cooldown). In a scope
    /// several users share, such as
    /// [`per_guild`](Self::per_guild), each use counts by the limit of the
    /// user who makes it.
    ///
    /// The function runs before every use, also one that is then rejected,
    /// so keep it quick. When it fails, the use fails with its error and is
    /// not counted. It applies to the cooldown of a command and to
    /// [`Ctx::check_cooldown`], [`Ctx::check_cooldown_for`] and
    /// [`Ctx::cooldown_left`]; the methods of `Cooldown` itself, such as
    /// [`check`](Self::check), do not know the user and use the cooldown's
    /// own limit. With [`owners_exempt`](Self::owners_exempt), it is not
    /// asked about owners.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::cooldown::CooldownLimit;
    /// use rda::prelude::*;
    ///
    /// const PREMIUM: RoleId = RoleId::new(1234).unwrap();
    ///
    /// /// Five seconds for premium members, the usual limit for the rest.
    /// async fn premium_first(ctx: Ctx) -> Result<CooldownLimit> {
    ///     let premium = ctx
    ///         .member()
    ///         .is_ok_and(|member| member.roles().contains(&PREMIUM));
    ///     Ok(if premium {
    ///         CooldownLimit::every(secs(5))
    ///     } else {
    ///         CooldownLimit::Usual
    ///     })
    /// }
    ///
    /// /// Draws a picture
    /// #[command(cooldown = per_user(secs(30)).limit_by(premium_first).owners_exempt())]
    /// async fn draw(ctx: Ctx) -> Result {
    ///     ctx.reply("Done!").await?;
    ///     Ok(())
    /// }
    /// ```
    #[must_use]
    pub fn limit_by<F, Fut>(mut self, choose: F) -> Self
    where
        F: Fn(Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = crate::Result<CooldownLimit>> + MaybeSend + 'static,
    {
        self.choose = Some(AssertUnwindSafe(Box::new(move |ctx| Box::pin(choose(ctx)))));
        self
    }

    /// The limit a use by `ctx` is held to; `None` when it has none.
    pub(crate) async fn held(&self, ctx: &Ctx) -> crate::Result<Option<Held>> {
        if self.owners_exempt
            && ctx
                .states()
                .get::<super::command::Owners>()
                .is_ok_and(|owners| owners.contains(ctx.user_id()))
        {
            return Ok(None);
        }
        let limit = match &self.choose {
            Some(choose) => choose(ctx.clone()).await?,
            None => CooldownLimit::Usual,
        };
        Ok(match limit {
            CooldownLimit::Usual => Some(self.usual()),
            CooldownLimit::Exempt => None,
            CooldownLimit::Rate { uses, period } => Some(Held(Rate {
                period,
                uses: NonZeroU32::new(uses).unwrap_or(NonZeroU32::MIN),
            })),
        })
    }

    /// The cooldown's own limit.
    fn usual(&self) -> Held {
        Held(Rate {
            period: self.period,
            uses: self.uses,
        })
    }

    /// Where uses are counted.
    pub fn cooldown_store(&self) -> CooldownStore {
        self.store
    }

    /// The name given with [`named`](Self::named).
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// What uses are counted by.
    pub fn scope(&self) -> CooldownScope {
        self.scope
    }

    /// The period.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// The uses allowed at once, given back one by one over the
    /// [`period`](Self::period).
    pub fn max_uses(&self) -> u32 {
        self.uses.get()
    }

    /// The key a use by `user`, in `guild` and `channel` if any, counts
    /// against. Without a server, server and member scopes fall back to
    /// the user; without a channel, the channel scope does too.
    pub fn key(
        &self,
        user: UserId,
        guild: Option<GuildId>,
        channel: Option<ChannelId>,
    ) -> CooldownKey {
        key_for(self.scope, user, guild, channel)
    }

    /// Records a use of `key` at `now`, or returns how long until a use
    /// would be allowed. A rejected use is not counted.
    ///
    /// # Errors
    ///
    /// The time left when `key` has used up its allowance.
    pub fn check(&self, key: CooldownKey, now: Mono) -> Result<(), Duration> {
        self.check_held(self.usual(), key, now)
    }

    /// [`check`](Self::check) with the limit `held`.
    pub(crate) fn check_held(
        &self,
        Held(rate): Held,
        key: CooldownKey,
        now: Mono,
    ) -> Result<(), Duration> {
        let (interval, tolerance) = (rate.interval(), rate.tolerance());
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if now.saturating_duration_since(keys.last_sweep) >= SWEEP_EVERY {
            // A key whose arrival time has passed has its whole allowance
            // back: the same as not being stored.
            keys.arrivals.retain(|_, arrival| *arrival > now);
            keys.last_sweep = now;
        }
        let arrival = keys.arrivals.get(&key).copied().unwrap_or(now).max(now);
        let ahead = arrival.saturating_duration_since(now);
        if ahead > tolerance {
            return Err(ahead - tolerance);
        }
        keys.arrivals.insert(key, arrival.saturating_add(interval));
        Ok(())
    }

    /// Records a use of `key` in `kv`, the store shared by the bot's
    /// processes, under the cooldown's `name`: the same check as
    /// [`check`](Self::check), timed by the store's clock. Each key is one
    /// entry that expires when its allowance is full again.
    ///
    /// The outer result is the store's: on an error nothing was recorded.
    /// The inner one is the check's, with the time left when `key` has
    /// used up its allowance.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store fails, or with
    /// [`Conflict`](rda_store::StoreErrorKind::Conflict) when other uses of
    /// the same key kept winning the race to record theirs.
    pub async fn check_shared(
        &self,
        kv: &dyn Kv,
        name: &str,
        key: CooldownKey,
    ) -> Result<Result<(), Duration>, StoreError> {
        self.check_shared_held(self.usual(), kv, name, key).await
    }

    /// [`check_shared`](Self::check_shared) with the limit `held`.
    pub(crate) async fn check_shared_held(
        &self,
        Held(rate): Held,
        kv: &dyn Kv,
        name: &str,
        key: CooldownKey,
    ) -> Result<Result<(), Duration>, StoreError> {
        const ATTEMPTS: usize = 8;
        let (interval, tolerance) = (rate.interval(), rate.tolerance());
        let entry_key = store_key(name, key);
        for _ in 0..ATTEMPTS {
            // The entry's expiry is the key's theoretical arrival time.
            let (expect, ahead) = match kv.get(&entry_key).await? {
                None => (Expect::Absent, Duration::ZERO),
                Some(entry) => {
                    let now = kv.now().await?;
                    let ahead = entry
                        .expires_at
                        .and_then(|at| at.checked_duration_since(now))
                        .unwrap_or_default();
                    (Expect::Version(entry.version), ahead)
                }
            };
            if ahead > tolerance {
                return Ok(Err(ahead - tolerance));
            }
            let ttl = ahead.saturating_add(interval);
            match kv.put(&entry_key, vec![1], Some(ttl), expect).await {
                Ok(_) => return Ok(Ok(())),
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::conflict(format!(
            "the shared cooldown `{name}` is used too often at once to record a use"
        )))
    }

    /// Logs that a shared use was counted locally: a warning the first
    /// time, then at debug level.
    pub(crate) fn fell_back(&self, why: &dyn std::fmt::Display) {
        let first = !self.warned.swap(true, std::sync::atomic::Ordering::Relaxed);
        if first {
            tracing::warn!(cooldown = ?self.name, %why, "a shared cooldown is counted in this process only");
        } else {
            tracing::debug!(cooldown = ?self.name, %why, "a shared cooldown is counted in this process only");
        }
    }

    /// How long until `key` may be used again at `now`;
    /// [`Duration::ZERO`] when it may be used right away. Counts nothing.
    pub fn time_left(&self, key: CooldownKey, now: Mono) -> Duration {
        self.time_left_held(self.usual(), key, now)
    }

    /// [`time_left`](Self::time_left) with the limit `held`.
    pub(crate) fn time_left_held(&self, Held(rate): Held, key: CooldownKey, now: Mono) -> Duration {
        let keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        let ahead = keys.arrivals.get(&key).map_or(Duration::ZERO, |arrival| {
            arrival.saturating_duration_since(now)
        });
        ahead.saturating_sub(rate.tolerance())
    }

    /// [`time_left`](Self::time_left) for uses counted in the store `kv`
    /// under `name`, as by [`check_shared`](Self::check_shared).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store fails.
    pub async fn time_left_shared(
        &self,
        kv: &dyn Kv,
        name: &str,
        key: CooldownKey,
    ) -> Result<Duration, StoreError> {
        self.time_left_shared_held(self.usual(), kv, name, key)
            .await
    }

    /// [`time_left_shared`](Self::time_left_shared) with the limit `held`.
    pub(crate) async fn time_left_shared_held(
        &self,
        Held(rate): Held,
        kv: &dyn Kv,
        name: &str,
        key: CooldownKey,
    ) -> Result<Duration, StoreError> {
        let Some(entry) = kv.get(&store_key(name, key)).await? else {
            return Ok(Duration::ZERO);
        };
        let now = kv.now().await?;
        let ahead = entry
            .expires_at
            .and_then(|at| at.checked_duration_since(now))
            .unwrap_or_default();
        Ok(ahead.saturating_sub(rate.tolerance()))
    }

    /// Forgets the uses of `key` counted in this process: it gets its
    /// whole allowance back.
    pub fn reset_key(&self, key: CooldownKey) {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .arrivals
            .remove(&key);
    }

    /// Forgets the uses of `key` counted in the store `kv` under `name`,
    /// as by [`check_shared`](Self::check_shared).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store fails; the uses still count then.
    pub async fn reset_shared(
        &self,
        kv: &dyn Kv,
        name: &str,
        key: CooldownKey,
    ) -> Result<(), StoreError> {
        kv.delete(&store_key(name, key), Expect::Any).await?;
        Ok(())
    }

    /// Forgets every use counted in this process: all keys get their whole
    /// allowance back.
    pub fn reset(&self) {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .arrivals
            .clear();
    }
}

impl std::fmt::Debug for Cooldown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cooldown")
            .field("scope", &self.scope)
            .field("period", &self.period)
            .field("uses", &self.uses)
            .field("store", &self.store)
            .field("name", &self.name)
            .field("owners_exempt", &self.owners_exempt)
            .field("limit_by", &self.choose.is_some())
            .finish_non_exhaustive()
    }
}

/// The store entry of `key` in the shared cooldown `name`.
fn store_key(name: &str, key: CooldownKey) -> String {
    match key {
        CooldownKey::Global => format!("rda:cooldown:{name}:all"),
        CooldownKey::User(user) => format!("rda:cooldown:{name}:u:{user}"),
        CooldownKey::Member(guild, user) => format!("rda:cooldown:{name}:m:{guild}:{user}"),
        CooldownKey::Channel(channel) => format!("rda:cooldown:{name}:c:{channel}"),
        CooldownKey::Guild(guild) => format!("rda:cooldown:{name}:g:{guild}"),
        CooldownKey::Custom(id) => format!("rda:cooldown:{name}:x:{id}"),
    }
}

/// The key for `scope`: see [`Cooldown::key`].
pub(crate) fn key_for(
    scope: CooldownScope,
    user: UserId,
    guild: Option<GuildId>,
    channel: Option<ChannelId>,
) -> CooldownKey {
    match (scope, guild, channel) {
        (CooldownScope::Global, ..) => CooldownKey::Global,
        (CooldownScope::Guild, Some(guild), _) => CooldownKey::Guild(guild),
        (CooldownScope::Member, Some(guild), _) => CooldownKey::Member(guild, user),
        (CooldownScope::Channel, _, Some(channel)) => CooldownKey::Channel(channel),
        _ => CooldownKey::User(user),
    }
}

/// The cooldowns of commands declared with the `cooldown` key, created on
/// first use and kept by the router.
#[derive(Default)]
pub(crate) struct CommandCooldowns(Mutex<HashMap<std::any::TypeId, Declared>>);

/// The cooldowns one command declared.
pub(crate) type Declared = std::sync::Arc<[std::sync::Arc<Cooldown>]>;

impl CommandCooldowns {
    /// The cooldowns of the command `id`, made by `make` the first time.
    pub(crate) fn get(
        &self,
        id: std::any::TypeId,
        make: impl FnOnce() -> Vec<Cooldown>,
    ) -> Declared {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        std::sync::Arc::clone(
            map.entry(id)
                .or_insert_with(|| make().into_iter().map(std::sync::Arc::new).collect()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Mono {
        Mono::ZERO.saturating_add(Duration::from_secs(seconds))
    }

    #[test]
    fn a_fixed_cooldown_allows_one_use_per_period() {
        let cooldown = Cooldown::per_user(Duration::from_secs(10));
        let key = CooldownKey::User(UserId::new(1).unwrap());
        let other = CooldownKey::User(UserId::new(2).unwrap());
        assert_eq!(cooldown.check(key, at(100)), Ok(()));
        assert_eq!(cooldown.check(key, at(104)), Err(Duration::from_secs(6)));
        assert_eq!(cooldown.check(other, at(104)), Ok(()), "keys are separate");
        assert_eq!(cooldown.check(key, at(110)), Ok(()));
    }

    #[test]
    fn one_key_can_be_asked_about_and_reset() {
        let cooldown = Cooldown::per_user(Duration::from_secs(10)).uses(2);
        let (key, other) = (CooldownKey::Custom(1), CooldownKey::Custom(2));
        for key in [key, key, other, other] {
            assert_eq!(cooldown.time_left(key, at(100)), Duration::ZERO);
            assert_eq!(cooldown.check(key, at(100)), Ok(()));
        }
        assert_eq!(cooldown.time_left(key, at(101)), Duration::from_secs(4));
        cooldown.reset_key(key);
        assert_eq!(cooldown.time_left(key, at(101)), Duration::ZERO);
        assert_eq!(cooldown.check(key, at(101)), Ok(()));
        assert!(cooldown.check(other, at(101)).is_err(), "still counted");
    }

    #[test]
    fn keys_fall_back_to_the_user_outside_a_server() {
        let user = UserId::new(1).unwrap();
        let guild = GuildId::new(2);
        let cooldown = Cooldown::per_guild(Duration::from_secs(1));
        assert_eq!(cooldown.key(user, None, None), CooldownKey::User(user));
        assert_eq!(
            cooldown.key(user, guild, None),
            CooldownKey::Guild(guild.unwrap())
        );
        let global = Cooldown::global(Duration::from_secs(1));
        assert_eq!(global.key(user, guild, None), CooldownKey::Global);
    }

    #[test]
    fn every_scope_counts_for_whom_its_name_says() {
        let user = UserId::new(1).unwrap();
        let guild = GuildId::new(2).unwrap();
        let channel = ChannelId::new(3).unwrap();
        let of_user = CooldownKey::User(user);
        let of_channel = CooldownKey::Channel(channel);
        for (scope, in_a_server, in_a_dm) in [
            (
                CooldownScope::Global,
                CooldownKey::Global,
                CooldownKey::Global,
            ),
            (CooldownScope::User, of_user, of_user),
            (
                CooldownScope::Member,
                CooldownKey::Member(guild, user),
                of_user,
            ),
            (CooldownScope::Channel, of_channel, of_channel),
            (CooldownScope::Guild, CooldownKey::Guild(guild), of_user),
        ] {
            let key = key_for(scope, user, Some(guild), Some(channel));
            assert_eq!(key, in_a_server, "{scope:?} in a server");
            let key = key_for(scope, user, None, Some(channel));
            assert_eq!(key, in_a_dm, "{scope:?} in a DM");
            let key = key_for(scope, user, Some(guild), None);
            let expected = match scope {
                CooldownScope::Channel => of_user,
                _ => in_a_server,
            };
            assert_eq!(key, expected, "{scope:?} without a channel");
        }
    }

    /// Two processes' cooldowns on one store share a burst of two uses per
    /// ten seconds by the store's clock.
    ///
    /// `slack` is how much real time the first three checks may take: zero
    /// on a paused clock, more on a real server, whose round trips count
    /// against the wait that is left.
    async fn shares_uses(
        kv: &dyn Kv,
        name: &str,
        slack: Duration,
        advance: impl AsyncFn(Duration),
    ) {
        let one = Cooldown::per_user(Duration::from_secs(10)).uses(2).shared();
        let two = Cooldown::per_user(Duration::from_secs(10)).uses(2).shared();
        assert_eq!(one.cooldown_store(), CooldownStore::Shared);
        let key = CooldownKey::User(UserId::new(7).unwrap());
        let other = CooldownKey::Member(GuildId::new(3).unwrap(), UserId::new(7).unwrap());
        assert_eq!(one.check_shared(kv, name, key).await.unwrap(), Ok(()));
        assert_eq!(two.check_shared(kv, name, key).await.unwrap(), Ok(()));
        let left = two.check_shared(kv, name, key).await.unwrap().unwrap_err();
        assert!(
            left > Duration::from_secs(4).saturating_sub(slack) && left <= Duration::from_secs(5),
            "one use per 5 s after the burst: {left:?}"
        );
        assert_eq!(one.check_shared(kv, name, other).await.unwrap(), Ok(()));
        let left = one.time_left_shared(kv, name, key).await.unwrap();
        assert!(left > Duration::ZERO && left <= Duration::from_secs(5));
        advance(Duration::from_secs(5)).await;
        assert_eq!(
            one.time_left_shared(kv, name, key).await.unwrap(),
            Duration::ZERO
        );
        assert_eq!(one.check_shared(kv, name, key).await.unwrap(), Ok(()));
        assert!(two.check_shared(kv, name, key).await.unwrap().is_err());
        one.reset_shared(kv, name, key).await.unwrap();
        assert_eq!(two.check_shared(kv, name, key).await.unwrap(), Ok(()));
        assert_eq!(two.check_shared(kv, name, key).await.unwrap(), Ok(()));
        assert!(one.check_shared(kv, name, key).await.unwrap().is_err());
        advance(Duration::from_secs(10)).await;
        // The allowance is full again: the entry has expired.
        assert!(kv.get(&store_key(name, key)).await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn shared_cooldowns_count_in_the_store() {
        use rda_base::time::Wall;
        use rda_rt::test::TestClock;

        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = rda_store::Memory::new(std::sync::Arc::new(clock.clone()));
        shares_uses(&store, "dice", Duration::ZERO, async |by| {
            clock.advance(by).await
        })
        .await;
        assert_eq!(
            store_key("dice", CooldownKey::Global),
            "rda:cooldown:dice:all"
        );
    }

    /// Runs only when `RDA_TEST_POSTGRES_URL` names a Postgres database.
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    #[tokio::test]
    async fn shared_cooldowns_count_in_postgres() {
        let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
            return;
        };
        let store = rda_postgres::PostgresStore::builder(&url)
            .schema("rda_test_store")
            .connect()
            .await
            .unwrap();
        let name = format!("test-{}", std::process::id());
        let clock = rda_rt::tokio::RealClock::new();
        shares_uses(&store, &name, Duration::from_secs(3), async |by| {
            rda_base::time::Clock::sleep(&clock, by).await;
        })
        .await;
    }

    /// Runs only when `RDA_TEST_REDIS_URL` names a Redis server.
    #[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
    #[tokio::test]
    async fn shared_cooldowns_count_in_redis() {
        let Some(url) = crate::test_redis::url() else {
            return;
        };
        let prefix = crate::test_redis::prefix("cooldown");
        let store = rda_redis::RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let name = format!("test-{}", std::process::id());
        let clock = rda_rt::tokio::RealClock::new();
        shares_uses(&store, &name, Duration::from_secs(3), async |by| {
            rda_base::time::Clock::sleep(&clock, by).await;
        })
        .await;
        crate::test_redis::delete_keys(&url, &prefix).await;
    }

    #[test]
    fn expired_keys_are_swept() {
        let cooldown = Cooldown::global(Duration::from_secs(1));
        assert_eq!(cooldown.check(CooldownKey::Global, at(100)), Ok(()));
        assert_eq!(cooldown.check(CooldownKey::Global, at(200)), Ok(()));
        let keys = cooldown.keys.lock().unwrap();
        assert_eq!(keys.arrivals.len(), 1, "only the fresh arrival is kept");
    }

    #[test]
    fn shared_cooldowns_keep_their_keys() {
        // As in RDA 0.1.1: with another key, everyone gets their whole
        // allowance back at an update, and during a rolling update the old
        // and the new processes count apart.
        let (user, guild) = (UserId::new(2).unwrap(), GuildId::new(1).unwrap());
        for (key, released) in [
            (CooldownKey::Global, "rda:cooldown:dice:all"),
            (CooldownKey::User(user), "rda:cooldown:dice:u:2"),
            (CooldownKey::Member(guild, user), "rda:cooldown:dice:m:1:2"),
            (
                CooldownKey::Channel(ChannelId::new(3).unwrap()),
                "rda:cooldown:dice:c:3",
            ),
            (CooldownKey::Guild(guild), "rda:cooldown:dice:g:1"),
            (CooldownKey::Custom(4), "rda:cooldown:dice:x:4"),
        ] {
            assert_eq!(store_key("dice", key), released);
        }
    }
}
