//! The settings of a guild as a whole: all types at once.

use std::any::TypeId;
use std::fmt;

use rda_model::id::GuildId;
use rda_model::raw::RawValue;
use rda_model::str::Str;
use rda_store::Expect;

use super::{ConfigSection, GuildConfig, decode, key, note_type};
use crate::__private::BoxFuture;
use crate::error::{Error, Result, ResultExt as _};
use crate::store::Store;

/// The settings types of a bot, to handle everything that is saved for a
/// guild at once: delete it when the bot leaves, back it up, or copy it to
/// another guild.
///
/// A client has one with every type that the bot and its plugins declared
/// ([`ClientBuilder::guild_config`](crate::client::ClientBuilder::guild_config)
/// and [`App::guild_config`](crate::plugin::App::guild_config)): take it as
/// `State<GuildConfigs>`. A type that is only used, but not declared, is
/// not in it. Elsewhere, put one together with [`with`](Self::with).
///
/// It is about [`GuildConfig`]. What the bot keeps in other places, such as
/// a database of its own, is not touched.
///
/// # Examples
///
/// ```
/// use rda::config::GuildConfigs;
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// # #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
/// # struct Welcome { text: String }
/// # impl rda::config::ConfigSection for Welcome { const NAME: &'static str = "welcome"; }
/// // Forgets a server when the bot is removed from it.
/// async fn forget(
///     left: GuildLeft,
///     configs: State<GuildConfigs>,
///     store: State<Store>,
/// ) -> Result {
///     configs.delete(&store, left.guild_id).await?;
///     Ok(())
/// }
///
/// # fn build(client: ClientBuilder) -> ClientBuilder {
/// client.guild_config::<Welcome>().on(forget)
/// # }
/// ```
#[derive(Clone, Debug, Default)]
pub struct GuildConfigs {
    sections: Vec<Section>,
}

/// What to do with one settings type, without the type.
#[derive(Clone, Copy)]
struct Section {
    name: &'static str,
    /// The [former names](ConfigSection::FORMER_NAMES), newest first.
    former: &'static [&'static str],
    type_id: TypeId,
    delete: for<'a> fn(&'a Store, GuildId) -> BoxFuture<'a, Result<bool>>,
    export: for<'a> fn(&'a Store, GuildId) -> BoxFuture<'a, Result<Option<RawValue>>>,
    check: fn(&[u8]) -> Result<()>,
    save: for<'a> fn(&'a Store, GuildId, Vec<u8>) -> BoxFuture<'a, Result<()>>,
}

impl fmt::Debug for Section {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.name.fmt(f)
    }
}

impl GuildConfigs {
    /// No settings types yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the type `T`. Adding a type again changes nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::{ConfigSection, GuildConfigs};
    ///
    /// #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    /// struct Welcome { text: String }
    /// impl ConfigSection for Welcome {
    ///     const NAME: &'static str = "welcome";
    /// }
    ///
    /// let configs = GuildConfigs::new().with::<Welcome>();
    /// assert_eq!(configs.names().collect::<Vec<_>>(), ["welcome"]);
    /// ```
    #[must_use]
    pub fn with<T: ConfigSection>(mut self) -> Self {
        let type_id = TypeId::of::<T>();
        if self.sections.iter().all(|known| known.type_id != type_id) {
            self.sections.push(Section {
                name: T::NAME,
                former: T::FORMER_NAMES,
                type_id,
                delete: |store, guild| Box::pin(GuildConfig::<T>::delete(store, guild)),
                export: |store, guild| Box::pin(export::<T>(store, guild)),
                check: |json| decode::<T>(json, "imported").map(drop),
                save: |store, guild, json| Box::pin(save::<T>(store, guild, json)),
            });
        }
        self
    }

    /// The [names](ConfigSection::NAME) of the types, in the order they were
    /// added.
    pub fn names(&self) -> impl Iterator<Item = &'static str> {
        self.sections.iter().map(|section| section.name)
    }

    /// Deletes everything saved for `guild`, so that all its settings are
    /// the defaults again. Returns how many of the types had something
    /// saved.
    ///
    /// It works on one type after the other: after an error, some may be
    /// deleted already. Call it again then.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn delete(&self, store: &Store, guild: GuildId) -> Result<usize> {
        let mut deleted = 0;
        for section in &self.sections {
            deleted += usize::from((section.delete)(store, guild).await?);
        }
        Ok(deleted)
    }

    /// Everything saved for `guild`, as it is in the store: to back it up,
    /// to give it to an admin as a file, or to
    /// [`import`](Self::import) it into another guild. Settings that were
    /// never changed are not in it.
    ///
    /// # Errors
    ///
    /// The store's error, or one naming the section when what is stored is
    /// no JSON.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::GuildConfigs;
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// /// Sends the settings of this server as a file
    /// #[command(guild_only, default_permissions = MANAGE_GUILD)]
    /// async fn backup(ctx: Ctx, configs: State<GuildConfigs>, store: State<Store>) -> Result {
    ///     let saved = configs.export(&store, ctx.guild_id()?).await?;
    ///     let file = Upload::bytes("settings.json", saved.to_json());
    ///     ctx.reply("Here they are.").file(file).ephemeral().await?;
    ///     Ok(())
    /// }
    /// ```
    pub async fn export(&self, store: &Store, guild: GuildId) -> Result<SavedConfigs> {
        let mut sections = Vec::new();
        for section in &self.sections {
            if let Some(value) = (section.export)(store, guild).await? {
                sections.push((Str::from(section.name), value));
            }
        }
        Ok(SavedConfigs { sections })
    }

    /// Saves `saved` for `guild`, replacing what is saved there under the
    /// same names. A backup from before a type was renamed fits too, by its
    /// [former names](ConfigSection::FORMER_NAMES).
    /// Settings that `saved` does not have stay as they are; to
    /// get exactly the state of a backup, [`delete`](Self::delete) first.
    ///
    /// Every part is read as its type before anything is saved, so a file
    /// that somebody changed by hand cannot leave settings behind that no
    /// longer parse. What a type *means* is not checked: settings from
    /// another guild name channels and roles that do not exist here, so ask
    /// for them again.
    ///
    /// # Errors
    ///
    /// A [user error](Error::is_user) naming the section, when one is not
    /// known here or does not parse; nothing is saved then. The store's
    /// error, after which a part may be saved already.
    pub async fn import(&self, store: &Store, guild: GuildId, saved: &SavedConfigs) -> Result<()> {
        let mut checked = Vec::with_capacity(saved.sections.len());
        for (name, value) in &saved.sections {
            let section = self
                .sections
                .iter()
                .find(|section| section.name == &**name || section.former.contains(&&**name))
                .ok_or_else(|| {
                    Error::user(format!("There are no settings called `{name}` here."))
                })?;
            let newest = saved.find(section.name, section.former);
            if newest.is_some_and(|newest| !std::ptr::eq(newest, value)) {
                continue;
            }
            let json = rda_model::json::to_vec(value)?;
            (section.check)(&json)
                .user_context(format!("The settings `{name}` cannot be read."))?;
            checked.push((section, json));
        }
        for (section, json) in checked {
            (section.save)(store, guild, json).await?;
        }
        Ok(())
    }
}

async fn export<T: ConfigSection>(store: &Store, guild: GuildId) -> Result<Option<RawValue>> {
    // A value that no longer parses as `T` is exported too: a backup is
    // most welcome then.
    let Some((key, entry)) = super::find::<T>(store, guild).await? else {
        return Ok(None);
    };
    let value = rda_model::json::from_slice(&mut entry.value.clone()).map_err(|error| {
        Error::internal(format!("the settings at `{key}` are no JSON: {error}"))
    })?;
    Ok(Some(value))
}

async fn save<T: ConfigSection>(store: &Store, guild: GuildId, json: Vec<u8>) -> Result<()> {
    note_type::<T>(store);
    let key = key::<T>(guild);
    let saved = store.kv().put(&key, json, None, Expect::Any).await;
    // Also after an error, which may have come after the value was saved.
    store.forget(&key);
    saved?;
    Ok(())
}

/// What [`GuildConfigs::export`] read: the saved settings of a guild by the
/// [name](ConfigSection::NAME) of their type.
///
/// It reads and writes as a JSON object, `{"welcome": {..}, "log": {..}}`,
/// with [`to_json`](Self::to_json) and [`from_json`](Self::from_json) or as
/// a part of a serde type of yours.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedConfigs {
    sections: Vec<(Str, RawValue)>,
}

impl SavedConfigs {
    /// Whether nothing is in it: the guild never changed a setting.
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    /// The names of the settings it has.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.sections.iter().map(|(name, _)| &**name)
    }

    /// What is saved under `name`, or else under the first of `former`.
    fn find(&self, name: &str, former: &[&str]) -> Option<&RawValue> {
        [&name].into_iter().chain(former).find_map(|name| {
            let mut sections = self.sections.iter();
            let (_, value) = sections.find(|(known, _)| **known == **name)?;
            Some(value)
        })
    }

    /// The settings of type `T` in it, if it has them, also under a
    /// [former name](ConfigSection::FORMER_NAMES) of the type.
    ///
    /// # Errors
    ///
    /// When they do not parse as `T`.
    pub fn get<T: ConfigSection>(&self) -> Result<Option<T>> {
        let Some(value) = self.find(T::NAME, T::FORMER_NAMES) else {
            return Ok(None);
        };
        decode(&rda_model::json::to_vec(value)?, "exported").map(Some)
    }

    /// Puts `settings` into it, replacing those of the same type.
    ///
    /// # Errors
    ///
    /// When they cannot be written as JSON.
    pub fn set<T: ConfigSection>(&mut self, settings: &T) -> Result<()> {
        let value = rda_model::json::from_slice(&mut rda_model::json::to_vec(settings)?)?;
        // Those under a former name are replaced as well.
        self.sections
            .retain(|(name, _)| **name == *T::NAME || !T::FORMER_NAMES.contains(&&**name));
        match self
            .sections
            .iter_mut()
            .find(|(name, _)| **name == *T::NAME)
        {
            Some((_, known)) => *known = value,
            None => self.sections.push((Str::from(T::NAME), value)),
        }
        Ok(())
    }

    /// Takes the settings of type `T` out, also those under a
    /// [former name](ConfigSection::FORMER_NAMES) of the type, and returns
    /// whether there were any. [`GuildConfigs::import`] resets settings that
    /// are missing to their defaults, so this is how to leave out what a
    /// copy for another server must not have, such as the IDs of channels.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::{ConfigSection, SavedConfigs};
    ///
    /// #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
    /// struct Welcome {
    ///     channel: Option<u64>,
    /// }
    ///
    /// impl ConfigSection for Welcome {
    ///     const NAME: &'static str = "welcome";
    /// }
    ///
    /// # fn main() -> rda::Result {
    /// let mut saved = SavedConfigs::default();
    /// saved.set(&Welcome { channel: Some(5) })?;
    /// assert!(saved.remove::<Welcome>());
    /// assert!(saved.is_empty());
    /// # Ok(()) }
    /// ```
    pub fn remove<T: ConfigSection>(&mut self) -> bool {
        let before = self.sections.len();
        self.sections
            .retain(|(name, _)| **name != *T::NAME && !T::FORMER_NAMES.contains(&&**name));
        self.sections.len() < before
    }

    /// It as JSON, for a file or a database.
    pub fn to_json(&self) -> String {
        let object = RawValue::Object(self.sections.clone());
        // A `RawValue` holds only what JSON can.
        let json = rda_model::json::to_vec(&object).unwrap_or_default();
        String::from_utf8(json).unwrap_or_default()
    }

    /// Reads what [`to_json`](Self::to_json) wrote.
    ///
    /// The settings themselves are only read by
    /// [`GuildConfigs::import`] and [`get`](Self::get).
    ///
    /// # Errors
    ///
    /// A [user error](Error::is_user) when `json` is no JSON object, as the
    /// file somebody uploads may be anything.
    pub fn from_json(json: &[u8]) -> Result<Self> {
        match rda_model::json::from_slice(&mut json.to_vec()) {
            Ok(RawValue::Object(sections)) => Ok(Self { sections }),
            Ok(_) => Err(Error::user("This is no file with settings.")),
            Err(error) => Err(Error::from(error).into_user("This is no file with settings.")),
        }
    }
}

impl serde_core::Serialize for SavedConfigs {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.sections.iter().map(|(name, value)| (name, value)))
    }
}

impl<'de> serde_core::Deserialize<'de> for SavedConfigs {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match RawValue::deserialize(deserializer)? {
            RawValue::Object(sections) => Ok(Self { sections }),
            _ => Err(serde_core::de::Error::custom(
                "saved settings are an object with one entry per settings type",
            )),
        }
    }
}
