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
//! [`GuildConfigs`] handles all settings of a guild at once: to delete them
//! when the bot leaves, to back them up or to copy them to another guild.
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
use rda_model::raw::RawValue;
use rda_store::{Expect, KvEntry, StoreError};

use crate::error::{Error, Result};

#[cfg(feature = "config-file")]
mod file;
mod live;
mod load;
mod whole;

pub use self::live::ConfigWatch;
pub(crate) use self::live::LiveConfig;
#[cfg(feature = "config-file")]
pub use self::live::SectionWatch;
pub(crate) use self::load::dev_guild_from_lookup;
pub use self::load::{Config, ConfigError, ConfigLoader, DEFAULT_FILE, Mode, ShardRange};
pub use self::whole::{GuildConfigs, SavedConfigs};
use crate::interaction::ctx::{Ctx, Extract};
pub use crate::log_format::{LogFormat, ParseLogFormatError};
use crate::store::Store;

/// How often [`GuildConfig::update`] retries after losing a race to
/// another writer before it gives up.
const UPDATE_ATTEMPTS: usize = 8;

/// A per-guild settings type. See the [module docs](self).
///
/// `Default` is the value of a guild that has not saved one; `Clone` lets
/// [`GuildConfig::update`] retry a change on a newer value. Keep the
/// serialized form backward compatible (give new fields
/// `#[serde(default)]`): a stored value that neither parses nor can be
/// [migrated](Self::migrate) makes reading it fail rather than silently
/// resetting a guild's settings.
pub trait ConfigSection:
    Serialize + DeserializeOwned + Default + Clone + Send + Sync + 'static
{
    /// The section's name in the store, unique among the bot's sections
    /// (for example `"welcome"`). A section that gets another name lists the
    /// old one in [`FORMER_NAMES`](Self::FORMER_NAMES).
    ///
    /// Two types with one name overwrite each other's values. In a plugin
    /// that others add to their bot, put the plugin's name in front
    /// (`"mycrate:welcome"`), and declare the type with
    /// [`App::guild_config`](crate::plugin::App::guild_config), so that a
    /// clash is found when the bot is built. Types that are not declared
    /// are compared when they are used: the second type of a name is
    /// logged as an error, once, and works on the same stored values.
    const NAME: &'static str;

    /// Names this section had before, newest first (none by default).
    ///
    /// The settings of a guild that has none under [`NAME`](Self::NAME) are
    /// read from the first of these names it has any under. The first
    /// [`update`](GuildConfig::update) saves them under the current name and
    /// leaves the old entry, so that an older build still finds it; that
    /// build does not see changes made since, nor does the new one see its.
    /// [`reset`](GuildConfig::reset) and [`delete`](GuildConfig::delete)
    /// remove the old entries too.
    const FORMER_NAMES: &'static [&'static str] = &[];

    /// Converts a stored value that does not parse as this type any more,
    /// such as one whose field had another type. `None`, the default, makes
    /// reading it fail.
    ///
    /// It is called only after parsing failed, so leave fields that parse to
    /// serde: `#[serde(default)]` for a new field and `#[serde(alias = "..")]`
    /// for a renamed one need no code here. The result is saved in the new
    /// form by the guild's next [`update`](GuildConfig::update).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::ConfigSection;
    /// use rda::model::raw::RawValue;
    /// use rda::prelude::*;
    ///
    /// #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    /// struct Logging {
    ///     // It was `channel`, one channel only.
    ///     channels: Vec<ChannelId>,
    /// }
    ///
    /// impl ConfigSection for Logging {
    ///     const NAME: &'static str = "logging";
    ///
    ///     fn migrate(stored: &RawValue) -> Option<Self> {
    ///         let channel = stored.get("channel")?.to_typed().ok()?;
    ///         Some(Self { channels: vec![channel] })
    ///     }
    /// }
    /// ```
    fn migrate(stored: &RawValue) -> Option<Self> {
        let _ = stored;
        None
    }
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
        note_type::<T>(store);
        let ticket = store.ticket();
        let Stored { value, version, .. } = read::<T>(store, guild).await?;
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
    /// `change` gets the newest stored value, which can be newer than the
    /// one [`get`](Self::get) gave. The save is a compare-and-set: if another
    /// writer saves in between, `change` runs again on that value, so it may
    /// run more than once and should only change the value it is given.
    ///
    /// Stored fields that `T` does not have are kept: those of a newer build
    /// running beside this one, or that ran before a rollback. (Only at the
    /// top level of the settings, not inside a nested struct.) For the same
    /// reason a field you remove from `T` stays in the store until the guild's
    /// settings are [reset](Self::reset).
    ///
    /// # Errors
    ///
    /// The store's error, an error when the value cannot be serialized,
    /// or a conflict error after repeated lost races (heavy contention).
    pub async fn update<R>(&mut self, mut change: impl FnMut(&mut T) -> R) -> Result<R> {
        note_type::<T>(&self.store);
        let key = key::<T>(self.guild);
        for _ in 0..UPDATE_ATTEMPTS {
            // The stored value, not the one loaded before: it has the fields
            // that `T` does not know.
            let stored = read::<T>(&self.store, self.guild).await?;
            self.value = stored.value;
            self.version = stored.version;
            let mut next = T::clone(&self.value);
            let result = change(&mut next);
            let bytes = with_unknown_fields(&stored.raw, &*self.value, &next)?;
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
        note_type::<T>(store);
        let mut deleted = false;
        // The current name last: after an error in between, the settings are
        // still there, not replaced by older ones.
        for name in T::FORMER_NAMES.iter().rev().chain([&T::NAME]) {
            let entry = key_of(name, guild);
            deleted |= store.kv().delete(&entry, Expect::Any).await?;
        }
        store.forget(&key::<T>(guild));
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
        Error::not_provided(format!(
            "`GuildConfig<{}>` needs a store: give the client one with `ClientBuilder::store`",
            std::any::type_name::<T>()
        ))
    })
}

/// Logs an error when another type is kept in `store` under the name of
/// `T`. The use goes on: reading an old type to move its values to a new
/// one is legitimate.
fn note_type<T: ConfigSection>(store: &Store) {
    if let Some(first) = store.note_section::<T>(T::NAME) {
        tracing::error!(
            section = T::NAME,
            "the settings types `{first}` and `{}` are both named `{}`, so each overwrites what \
             the other saved; give one another `ConfigSection::NAME`",
            std::any::type_name::<T>(),
            T::NAME
        );
    }
}

/// The store key of section `T` for `guild`.
fn key<T: ConfigSection>(guild: GuildId) -> String {
    key_of(T::NAME, guild)
}

fn key_of(section: &str, guild: GuildId) -> String {
    format!("rda:config:{section}:{}", guild.get())
}

/// A guild's settings as they are in the backend.
struct Stored<T> {
    value: Arc<T>,
    /// The version of the entry under the current name, if there is one.
    version: Option<u64>,
    /// The JSON the value was read from; empty when there is none.
    raw: Vec<u8>,
}

/// Reads and decodes the settings of `guild` from the backend, bypassing the
/// cache: those under the section's name or else under a former one.
async fn read<T: ConfigSection>(store: &Store, guild: GuildId) -> Result<Stored<T>> {
    let Some((key, entry)) = find::<T>(store, guild).await? else {
        return Ok(Stored {
            value: Arc::default(),
            version: None,
            raw: Vec::new(),
        });
    };
    Ok(Stored {
        value: Arc::new(decode(&entry.value, &key)?),
        version: (key == key_of(T::NAME, guild)).then_some(entry.version),
        raw: entry.value,
    })
}

/// The entry with the settings of `guild` and its key: under the section's
/// name, or else under a former one.
async fn find<T: ConfigSection>(
    store: &Store,
    guild: GuildId,
) -> Result<Option<(String, KvEntry)>> {
    for name in [&T::NAME].into_iter().chain(T::FORMER_NAMES) {
        let key = key_of(name, guild);
        if let Some(entry) = store.kv().get(&key).await? {
            return Ok(Some((key, entry)));
        }
    }
    Ok(None)
}

/// Decodes the settings stored under `key`, converting an older form.
fn decode<T: ConfigSection>(json: &[u8], key: &str) -> Result<T> {
    // Parsing may change the buffer.
    let error = match rda_model::json::from_slice(&mut json.to_vec()) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    rda_model::json::from_slice::<RawValue>(&mut json.to_vec())
        .ok()
        .and_then(|stored| T::migrate(&stored))
        .ok_or_else(|| {
            Error::internal(format!(
                "the stored `{}` settings ({key}) no longer match their type: {}",
                T::NAME,
                error.message()
            ))
        })
}

/// The JSON of `next`, with the fields of `stored` that `T` does not have.
/// `current` is `stored` as a `T`.
fn with_unknown_fields<T: ConfigSection>(stored: &[u8], current: &T, next: &T) -> Result<Vec<u8>> {
    let json = rda_model::json::to_vec(next)?;
    let parse = |json: &[u8]| rda_model::json::from_slice::<RawValue>(&mut json.to_vec()).ok();
    let (Some(RawValue::Object(stored)), Some(known), Some(new)) = (
        parse(stored),
        parse(&rda_model::json::to_vec(current)?),
        parse(&json),
    ) else {
        return Ok(json);
    };
    if !matches!(new, RawValue::Object(_)) {
        return Ok(json);
    }
    let unknown: Vec<_> = stored
        .into_iter()
        .filter(|(name, _)| known.get(name).is_none() && new.get(name).is_none())
        .collect();
    if unknown.is_empty() {
        return Ok(json);
    }
    // A field may still mean something to `T`: the old name of a renamed one,
    // say. Keep only what does not change how the settings read.
    let expected = canonical(&new);
    let add = |fields: Vec<_>| -> Option<Vec<u8>> {
        let fields = rda_model::json::to_vec(&RawValue::Object(fields)).ok()?;
        let mut merged = json.strip_suffix(b"}")?.to_vec();
        if merged.len() > 1 {
            merged.push(b',');
        }
        merged.extend_from_slice(&fields[1..]);
        let read = rda_model::json::from_slice::<T>(&mut merged.clone()).ok()?;
        let read = parse(&rda_model::json::to_vec(&read).ok()?)?;
        (canonical(&read) == expected).then_some(merged)
    };
    if let Some(merged) = add(unknown.clone()) {
        return Ok(merged);
    }
    let harmless: Vec<_> = unknown
        .into_iter()
        .filter(|field| add(vec![field.clone()]).is_some())
        .collect();
    if harmless.is_empty() {
        return Ok(json);
    }
    let merged = add(harmless);
    Ok(merged.unwrap_or(json))
}

/// `value` as text that is the same for the same settings: the entries of
/// maps and sets, which serialize in any order, are sorted.
fn canonical(value: &RawValue) -> String {
    match value {
        RawValue::Object(entries) => {
            let mut parts: Vec<String> = entries
                .iter()
                .map(|(name, value)| format!("{name:?}:{}", canonical(value)))
                .collect();
            parts.sort_unstable();
            format!("{{{}}}", parts.join(","))
        }
        RawValue::Array(items) => {
            let mut parts: Vec<String> = items.iter().map(canonical).collect();
            parts.sort_unstable();
            format!("[{}]", parts.join(","))
        }
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_keeps_its_key() {
        // As in RDA 0.1.1: under another key, every server loses its
        // settings at an update.
        let guild = GuildId::new(42).unwrap();
        assert_eq!(key_of("welcome", guild), "rda:config:welcome:42");
    }
}
