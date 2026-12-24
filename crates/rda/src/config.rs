//! The bot's configuration: [`Config`] from `rda.toml`, `RDA_*`
//! environment variables and arguments, and per-guild settings kept in the
//! bot's [`Store`].
//!
//! # Process configuration
//!
//! [`Config::load`] merges the layers (later ones win) and refuses
//! configuration that is wrong or ambiguous, such as an unknown `RDA_*`
//! variable; see [`Config`] for the settings. A client given one with
//! [`ClientBuilder::config`](crate::client::ClientBuilder::config) re-reads
//! it on [`Reload`](crate::event::Reload) and hands the bot's changed
//! sections to a [`ConfigWatch`]. The `rda.toml` layer and sections need
//! the `config-file` feature.
//!
//! ```toml
//! # rda.toml
//! dev_guild = 81384788765712384
//! log_format = "json"
//!
//! [music]
//! volume = 80
//! api_key_file = "/run/secrets/music-api-key"
//! ```
//!
//! # Per-guild settings
//!
//! A settings type implements [`ConfigSection`]: a serde-serializable
//! struct with a `Default` (what a guild that never changed anything
//! gets) and a [`NAME`](ConfigSection::NAME) that keys it in the store.
//! Commands take it as a [`GuildConfig<T>`] parameter, which reads the
//! current value for the guild the command was used in:
//!
//! ```
//! use rda::config::{ConfigSection, GuildConfig};
//! use rda::prelude::*;
//!
//! #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
//! struct Welcome {
//!     enabled: bool,
//!     text: String,
//! }
//!
//! impl ConfigSection for Welcome {
//!     const NAME: &'static str = "welcome";
//! }
//!
//! /// Sets the welcome message
//! #[command(guild_only, default_permissions = MANAGE_GUILD)]
//! async fn set_welcome(ctx: Ctx, mut welcome: GuildConfig<Welcome>, text: String) -> Result {
//!     welcome.update(|welcome| {
//!         welcome.enabled = true;
//!         welcome.text = text.clone();
//!     }).await?;
//!     ctx.reply("Saved.").await?;
//!     Ok(())
//! }
//! ```
//!
//! # Consistency
//!
//! [`update`](GuildConfig::update) is a compare-and-set on the stored
//! version: two concurrent updates (from two commands, or two processes
//! sharing a backend) never lose each other's change; the later one is
//! retried on the newer value. Reads are served from the store's cache
//! for up to [`Store::cache_for`]; a change made through this process is
//! seen at once, one made by another process within that time.

use std::any::Any;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use rda_model::id::GuildId;
use rda_model::json::{DeserializeOwned, Serialize};
use rda_store::{Expect, StoreError};

use crate::error::{Error, Result};

#[cfg(feature = "config-file")]
mod file;
mod live;
mod load;

pub use self::live::ConfigWatch;
pub(crate) use self::live::LiveConfig;
#[cfg(feature = "config-file")]
pub use self::live::SectionWatch;
pub(crate) use self::load::dev_guild_from_lookup;
pub use self::load::{Config, ConfigError, ConfigLoader, DEFAULT_FILE, Mode, ShardRange};
use crate::interaction::ctx::{Ctx, Extract};
use crate::store::Store;

/// How often [`GuildConfig::update`] retries after losing a race to
/// another writer before it gives up.
const UPDATE_ATTEMPTS: usize = 8;

/// A per-guild settings type. See the [module docs](self).
///
/// `Default` is the value of a guild that has not saved one; `Clone` lets
/// [`GuildConfig::update`] retry a change on a newer value. Keep the
/// serialized form backward compatible (give new fields
/// `#[serde(default)]`): a stored value that no longer parses makes
/// reading it fail rather than silently resetting a guild's settings.
pub trait ConfigSection:
    Serialize + DeserializeOwned + Default + Clone + Send + Sync + 'static
{
    /// The section's name in the store, unique among the bot's sections
    /// (for example `"welcome"`). Changing it orphans the stored values.
    const NAME: &'static str;
}

/// The settings of type `T` for one guild, read from the [`Store`]. Derefs
/// to `T`. See the [module docs](self).
///
/// As a command parameter it reads the settings of the guild the command
/// was used in; outside a guild the command answers that it only works in
/// a server. It needs a store on the client
/// ([`ClientBuilder::store`](crate::client::ClientBuilder::store)).
pub struct GuildConfig<T> {
    store: Store,
    guild: GuildId,
    value: Arc<T>,
    version: Option<u64>,
}

impl<T: ConfigSection> GuildConfig<T> {
    /// Reads the settings of `guild` from `store` (its cache first),
    /// giving `T::default()` when the guild has none.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be read, or an error naming the
    /// section when the stored value does not parse as `T`.
    pub async fn load(store: &Store, guild: GuildId) -> Result<Self> {
        let key = key::<T>(guild);
        if let Some(cached) = store.cached(&key)
            && let Ok(value) = Arc::downcast::<T>(cached.value)
        {
            return Ok(Self {
                store: store.clone(),
                guild,
                value,
                version: cached.version,
            });
        }
        let ticket = store.ticket();
        let (value, version) = read::<T>(store, &key).await?;
        store.remember(
            &key,
            Arc::clone(&value) as Arc<dyn Any + Send + Sync>,
            version,
            ticket,
        );
        Ok(Self {
            store: store.clone(),
            guild,
            value,
            version,
        })
    }

    /// The guild these settings belong to.
    pub fn guild(&self) -> GuildId {
        self.guild
    }

    /// The settings as read (or as last written through this value).
    pub fn get(&self) -> &T {
        &self.value
    }

    /// Changes the settings with `change` and saves them, returning what
    /// `change` returned.
    ///
    /// The save is a compare-and-set: if another writer saved first,
    /// the newer value is read and `change` runs again on it, so it may
    /// run more than once and should only change the value it is given.
    ///
    /// # Errors
    ///
    /// The store's error, an error when the value cannot be serialized,
    /// or a conflict error after repeated lost races (heavy contention).
    pub async fn update<R>(&mut self, mut change: impl FnMut(&mut T) -> R) -> Result<R> {
        let key = key::<T>(self.guild);
        for _ in 0..UPDATE_ATTEMPTS {
            let mut next = T::clone(&self.value);
            let result = change(&mut next);
            let bytes = rda_model::json::to_vec(&next)?;
            let expect = self.version.map_or(Expect::Absent, Expect::Version);
            let ticket = self.store.ticket();
            match self.store.kv().put(&key, bytes, None, expect).await {
                Ok(version) => {
                    let value = Arc::new(next);
                    self.store.remember(
                        &key,
                        Arc::clone(&value) as Arc<dyn Any + Send + Sync>,
                        Some(version),
                        ticket,
                    );
                    self.value = value;
                    self.version = Some(version);
                    return Ok(result);
                }
                Err(error) if error.is_conflict() => {
                    // Someone else saved first: start over from their value.
                    self.store.forget(&key);
                    let (value, version) = read::<T>(&self.store, &key).await?;
                    self.value = value;
                    self.version = version;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::from(StoreError::conflict(format!(
            "the `{}` settings of guild {} kept changing while they were saved",
            T::NAME,
            self.guild
        ))))
    }

    /// Deletes the saved settings of `guild`, so it gets `T::default()`
    /// again, without reading them first. Returns whether the guild had
    /// any.
    ///
    /// Use it where [`load`](Self::load) fails because the stored value no
    /// longer matches `T` (the type changed in a way old values do not
    /// parse as): a "reset settings" command that takes a `GuildConfig<T>`
    /// parameter fails before it runs, one that calls this works. With
    /// loaded settings, [`reset`](Self::reset) does the same.
    ///
    /// # Errors
    ///
    /// The store's error.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::{ConfigSection, GuildConfig};
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// # #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    /// # struct Welcome { text: String }
    /// # impl ConfigSection for Welcome { const NAME: &'static str = "welcome"; }
    /// /// Forgets the settings of this server
    /// #[rda::command]
    /// async fn reset_settings(ctx: Ctx, State(store): State<Store>) -> Result {
    ///     GuildConfig::<Welcome>::delete(&store, ctx.guild_id()?).await?;
    ///     ctx.reply("The settings are back to their defaults.").await?;
    ///     Ok(())
    /// }
    /// ```
    pub async fn delete(store: &Store, guild: GuildId) -> Result<bool> {
        let key = key::<T>(guild);
        let deleted = store.kv().delete(&key, Expect::Any).await?;
        store.forget(&key);
        Ok(deleted)
    }

    /// Deletes the guild's saved settings, so it gets `T::default()` again.
    /// When they cannot even be read, use [`delete`](Self::delete).
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn reset(&mut self) -> Result<()> {
        Self::delete(&self.store, self.guild).await?;
        self.value = Arc::new(T::default());
        self.version = None;
        Ok(())
    }
}

impl<T> Deref for GuildConfig<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for GuildConfig<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuildConfig")
            .field("guild", &self.guild)
            .field("value", &self.value)
            .field("version", &self.version)
            .finish()
    }
}

impl<T: ConfigSection> Extract for GuildConfig<T> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        let guild = ctx.guild_id()?;
        let store = needs_store::<T>(ctx.state::<Store>())?;
        Self::load(&store.0, guild).await
    }
}

/// A prefix command reads the settings of the server its message was sent
/// in, the same way.
impl<T: ConfigSection> crate::interaction::ctx::HybridExtract for GuildConfig<T> {}

impl crate::event::EventCtx {
    /// The settings of type `T` for guild `guild`, read from the client's
    /// [`Store`]: what a [`GuildConfig<T>`] command parameter gives, for
    /// event handlers, which have no guild of their own to read it for.
    /// Pass the guild the event belongs to, such as
    /// `member.guild_id`. A guild that never saved settings gets
    /// `T::default()`.
    ///
    /// It is the same as `GuildConfig::<T>::load(&store, guild)` with the
    /// client's store, served from the store's cache like every read.
    ///
    /// # Errors
    ///
    /// An internal error when the client has no store (add one with
    /// [`ClientBuilder::store`](crate::client::ClientBuilder::store)); the
    /// store's error when it cannot be read, or an error naming the
    /// section when the stored value does not parse as `T`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::ConfigSection;
    /// use rda::prelude::*;
    ///
    /// #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    /// struct Welcome {
    ///     channel: Option<ChannelId>,
    ///     text: String,
    /// }
    ///
    /// impl ConfigSection for Welcome {
    ///     const NAME: &'static str = "welcome";
    /// }
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder.on(async |member: GuildMemberAdd, ctx: EventCtx| {
    ///     let welcome = ctx.guild_config::<Welcome>(member.guild_id).await?;
    ///     if let Some(channel) = welcome.channel {
    ///         channel.send(&ctx, welcome.text.clone()).await?;
    ///     }
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub async fn guild_config<T: ConfigSection>(&self, guild: GuildId) -> Result<GuildConfig<T>> {
        load_guild_config(self.state::<Store>(), guild).await
    }
}

/// Loads `T` of `guild` from the `store` of a context.
pub(crate) async fn load_guild_config<T: ConfigSection>(
    store: Result<crate::interaction::ctx::State<Store>>,
    guild: GuildId,
) -> Result<GuildConfig<T>> {
    let store = needs_store::<T>(store)?;
    GuildConfig::load(&store.0, guild).await
}

/// The store `GuildConfig<T>` reads from, or an error saying how to add
/// one when the client has none.
fn needs_store<T>(
    store: Result<crate::interaction::ctx::State<Store>>,
) -> Result<crate::interaction::ctx::State<Store>> {
    store.map_err(|_| {
        Error::internal(format!(
            "`GuildConfig<{}>` needs a store: give the client one with `ClientBuilder::store`",
            std::any::type_name::<T>()
        ))
    })
}

/// The store key of section `T` for `guild`.
fn key<T: ConfigSection>(guild: GuildId) -> String {
    format!("rda:config:{}:{}", T::NAME, guild.get())
}

/// Reads and decodes `key` from the backend, bypassing the cache.
async fn read<T: ConfigSection>(store: &Store, key: &str) -> Result<(Arc<T>, Option<u64>)> {
    match store.kv().get(key).await? {
        None => Ok((Arc::new(T::default()), None)),
        Some(mut entry) => {
            let value: T = rda_model::json::from_slice(&mut entry.value).map_err(|error| {
                Error::internal(format!(
                    "the stored `{}` settings ({key}) no longer match their type: {error}",
                    T::NAME
                ))
            })?;
            Ok((Arc::new(value), Some(entry.version)))
        }
    }
}
