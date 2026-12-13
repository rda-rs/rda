//! Cooldowns: how often a command may be used.
//!
//! A [`Cooldown`] allows `uses` uses per `period` for each key: per user,
//! per member (user in one server), per channel, per server or once for
//! everyone. On a command it is set with the `cooldown` key:
//!
//! ```ignore
//! #[rda::command(cooldown = per_user(secs(10)))]          // once per 10 s
//! #[rda::command(cooldown = per_guild(mins(1)).uses(3))]  // 3 per minute
//! ```
//!
//! A use that comes too early fails with a user error of kind
//! [`ErrorKind::Cooldown`](crate::error::ErrorKind::Cooldown) saying how
//! long to wait. Checks run first, so a use a check rejects costs nothing.
//!
//! The algorithm is GCRA (the generic cell rate algorithm): each key keeps
//! a single "theoretical arrival time", and uses are spread evenly over
//! the period with a burst of `uses`. It is exact within one process;
//! several processes each keep their own counts.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::id::{ChannelId, GuildId, UserId};

/// How long between sweeps of keys whose cooldown has run out.
const SWEEP_EVERY: Duration = Duration::from_secs(30);

/// What a [`Cooldown`] counts uses by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Scope {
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
}

/// A limit of `uses` uses per `period` for each key. See the
/// [module documentation](self).
///
/// # Examples
///
/// ```
/// use rda::interaction::cooldown::{Cooldown, CooldownKey};
/// use rda_base::time::{Mono, secs};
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
    scope: Scope,
    period: Duration,
    uses: NonZeroU32,
    keys: Mutex<Keys>,
}

#[derive(Default)]
struct Keys {
    /// The theoretical arrival time of each key's next use.
    arrivals: HashMap<CooldownKey, Mono>,
    last_sweep: Mono,
}

impl Cooldown {
    fn new(scope: Scope, period: Duration) -> Self {
        Self {
            scope,
            period,
            uses: NonZeroU32::MIN,
            keys: Mutex::default(),
        }
    }

    /// One use per `period` for everyone together.
    pub fn global(period: Duration) -> Self {
        Self::new(Scope::Global, period)
    }

    /// One use per `period` for each user.
    pub fn per_user(period: Duration) -> Self {
        Self::new(Scope::User, period)
    }

    /// One use per `period` for each user in each server (per user in
    /// DMs).
    pub fn per_member(period: Duration) -> Self {
        Self::new(Scope::Member, period)
    }

    /// One use per `period` in each channel.
    pub fn per_channel(period: Duration) -> Self {
        Self::new(Scope::Channel, period)
    }

    /// One use per `period` in each server (per user in DMs).
    pub fn per_guild(period: Duration) -> Self {
        Self::new(Scope::Guild, period)
    }

    /// Allows `uses` uses per period instead of one: up to `uses` at once,
    /// then one every `period / uses`. Zero counts as one.
    #[must_use]
    pub fn uses(mut self, uses: u32) -> Self {
        self.uses = NonZeroU32::new(uses).unwrap_or(NonZeroU32::MIN);
        self
    }

    /// What uses are counted by.
    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The period.
    pub fn period(&self) -> Duration {
        self.period
    }

    /// The uses allowed per period.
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
        let interval = self.period / self.uses.get();
        // How far ahead of `now` the next arrival may be: the burst.
        let tolerance = self.period.saturating_sub(interval);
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

    /// Forgets every use: all keys get their whole allowance back.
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
            .finish_non_exhaustive()
    }
}

/// The key for `scope`: see [`Cooldown::key`].
pub(crate) fn key_for(
    scope: Scope,
    user: UserId,
    guild: Option<GuildId>,
    channel: Option<ChannelId>,
) -> CooldownKey {
    match (scope, guild, channel) {
        (Scope::Global, ..) => CooldownKey::Global,
        (Scope::Guild, Some(guild), _) => CooldownKey::Guild(guild),
        (Scope::Member, Some(guild), _) => CooldownKey::Member(guild, user),
        (Scope::Channel, _, Some(channel)) => CooldownKey::Channel(channel),
        _ => CooldownKey::User(user),
    }
}

/// The cooldowns of commands declared with the `cooldown` key, created on
/// first use and kept by the router.
#[derive(Default)]
pub(crate) struct CommandCooldowns(Mutex<HashMap<std::any::TypeId, std::sync::Arc<Cooldown>>>);

impl CommandCooldowns {
    /// The cooldown of the command `id`, made by `make` the first time.
    pub(crate) fn get(
        &self,
        id: std::any::TypeId,
        make: impl FnOnce() -> Cooldown,
    ) -> std::sync::Arc<Cooldown> {
        let mut map = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        std::sync::Arc::clone(map.entry(id).or_insert_with(|| std::sync::Arc::new(make())))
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
    fn expired_keys_are_swept() {
        let cooldown = Cooldown::global(Duration::from_secs(1));
        assert_eq!(cooldown.check(CooldownKey::Global, at(100)), Ok(()));
        assert_eq!(cooldown.check(CooldownKey::Global, at(200)), Ok(()));
        let keys = cooldown.keys.lock().unwrap();
        assert_eq!(keys.arrivals.len(), 1, "only the fresh arrival is kept");
    }
}
