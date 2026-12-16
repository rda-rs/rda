//! [`ExternalStore`]: a second, asynchronous place to look for guild data
//! the local cache does not hold, such as a cache projection that another
//! process keeps in Redis.

use std::fmt;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_model::channel::Thread;
use rda_model::guild::{Guild, GuildChannel, GuildMember, GuildRole};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};

/// Guild data kept outside this process, read when the local cache misses.
///
/// The [`Cache`](crate::Cache) is synchronous and holds only what this
/// process's events put into it: a worker holds the guilds of its
/// partitions, a bot with a narrow [`CachePolicy`](crate::CachePolicy)
/// holds no members. An external store fills the gap between that cache
/// and a REST request: the resolver chain asks the local cache first, then
/// the external store, then Discord.
///
/// ```text
/// local cache (sync) → ExternalStore (async) → REST (single-flight GET)
/// ```
///
/// A typical store is a *cache projection*: a process that receives the
/// gateway events (a gateway proxy) writes guilds, channels, roles and
/// members to a shared database, and every other process reads them from
/// there (`rda_redis::RedisCacheProjection`). The store is read-only for
/// its readers; it never replaces the local cache and is never written by
/// the resolver.
///
/// # Contract
///
/// - `Ok(None)` means the store does not have the item: the caller goes on
///   to REST. A store must never invent data.
/// - What a store returns may be older than the local cache would be (a
///   projection lags its writer by the time a write takes). Use it where a
///   REST response of the same age would be fine; for decisions that need
///   the newest state, fetch from Discord.
/// - [`ExternalStoreError`] means the store could not answer (unreachable,
///   or the data is unreadable). Callers treat it like a miss and go to
///   REST, so a failing store slows the bot down but never breaks it.
pub trait ExternalStore: MaybeSend + MaybeSync + 'static {
    /// The guild's metadata (name, owner, features, roles, emojis,
    /// stickers), without channels or members.
    ///
    /// # Errors
    ///
    /// [`ExternalStoreError`] when the store cannot answer.
    fn guild(&self, guild: GuildId) -> BoxFuture<'_, Result<Option<Guild>, ExternalStoreError>>;

    /// A guild channel by its ID. Threads are read with
    /// [`thread`](Self::thread); DM channels are not kept.
    ///
    /// # Errors
    ///
    /// [`ExternalStoreError`] when the store cannot answer.
    fn channel(
        &self,
        channel: ChannelId,
    ) -> BoxFuture<'_, Result<Option<GuildChannel>, ExternalStoreError>>;

    /// A thread by its ID: an active one, or an archived one the store
    /// saw being archived.
    ///
    /// The default implementation has no threads (`Ok(None)`), for stores
    /// that do not keep them. The bot's own thread member (`member`) is
    /// specific to the process that received it; stores may leave it out.
    ///
    /// # Errors
    ///
    /// [`ExternalStoreError`] when the store cannot answer.
    fn thread(
        &self,
        thread: ChannelId,
    ) -> BoxFuture<'_, Result<Option<Thread>, ExternalStoreError>> {
        let _ = thread;
        Box::pin(async { Ok(None) })
    }

    /// A role of `guild`.
    ///
    /// # Errors
    ///
    /// [`ExternalStoreError`] when the store cannot answer.
    fn role(
        &self,
        guild: GuildId,
        role: RoleId,
    ) -> BoxFuture<'_, Result<Option<GuildRole>, ExternalStoreError>>;

    /// The member `user` of `guild`. Stores usually keep only some members
    /// (the projection keeps the ones its writer saw, up to a limit per
    /// guild), so a miss says nothing about whether the user is a member.
    ///
    /// # Errors
    ///
    /// [`ExternalStoreError`] when the store cannot answer.
    fn member(
        &self,
        guild: GuildId,
        user: UserId,
    ) -> BoxFuture<'_, Result<Option<GuildMember>, ExternalStoreError>>;
}

/// An [`ExternalStore`] could not answer.
#[derive(Debug)]
pub struct ExternalStoreError {
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl ExternalStoreError {
    /// An error caused by `source`. Its message must not contain
    /// credentials, such as a password in a connection URL.
    pub fn new(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> Self {
        Self {
            source: source.into(),
        }
    }
}

impl fmt::Display for ExternalStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the external cache store could not answer ({}); the data is fetched from Discord instead",
            self.source
        )
    }
}

impl std::error::Error for ExternalStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store that has nothing.
    struct Empty;

    impl ExternalStore for Empty {
        fn guild(&self, _: GuildId) -> BoxFuture<'_, Result<Option<Guild>, ExternalStoreError>> {
            Box::pin(async { Ok(None) })
        }
        fn channel(
            &self,
            _: ChannelId,
        ) -> BoxFuture<'_, Result<Option<GuildChannel>, ExternalStoreError>> {
            Box::pin(async { Ok(None) })
        }
        fn role(
            &self,
            _: GuildId,
            _: RoleId,
        ) -> BoxFuture<'_, Result<Option<GuildRole>, ExternalStoreError>> {
            Box::pin(async { Err(ExternalStoreError::new("connection refused")) })
        }
        fn member(
            &self,
            _: GuildId,
            _: UserId,
        ) -> BoxFuture<'_, Result<Option<GuildMember>, ExternalStoreError>> {
            Box::pin(async { Ok(None) })
        }
    }

    /// Polls a future that is ready at once.
    fn ready<T>(mut future: BoxFuture<'_, T>) -> T {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        match future.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(value) => value,
            std::task::Poll::Pending => unreachable!("the test store is ready at once"),
        }
    }

    #[test]
    fn stores_are_usable_as_trait_objects_and_errors_explain_the_fallback() {
        let store: Box<dyn ExternalStore> = Box::new(Empty);
        let guild = GuildId::new(1).unwrap();
        let missing: Result<Option<Guild>, _> = ready(store.guild(guild));
        assert!(missing.unwrap().is_none());
        let thread = ready(store.thread(ChannelId::new(3).unwrap()));
        assert!(thread.unwrap().is_none(), "the default keeps no threads");
        let error = ready(store.role(guild, RoleId::new(2).unwrap())).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("connection refused"), "{message}");
        assert!(message.contains("from Discord"), "{message}");
        assert!(std::error::Error::source(&error).is_some());
    }
}
