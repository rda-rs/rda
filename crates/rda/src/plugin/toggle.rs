//! Turning a plugin on or off per guild.
//!
//! A plugin that calls [`App::toggleable`](super::App::toggleable) can be
//! switched off in a guild without a restart: its commands and component
//! clicks then answer that the feature is turned off there, and nothing
//! else of the plugin runs for them. The switch is kept in the bot's
//! [`Store`]; change it with [`PluginToggles`], for example from a
//! settings command.
//!
//! Commands, clicks (also on the Views and flows the plugin opened), modal
//! submissions and autocomplete requests are gated, and the event handlers
//! added with [`App::on_enabled`](super::App::on_enabled). The other event
//! handlers, tasks and jobs run in every guild (check
//! [`PluginToggles::is_on`] in them where it matters), and the commands
//! stay registered with Discord. To hide a command too, combine this with
//! per-guild command updates.
//!
//! The gate is a middleware of the plugin's scope for commands,
//! components, modals and autocomplete, and runs in registration order with the plugin's own middleware:
//! call [`App::toggleable`](super::App::toggleable) before
//! [`App::middleware`](super::App::middleware), so that no middleware of
//! the plugin runs where it is off.

use std::any::{Any, TypeId};
use std::sync::Arc;

use rda_model::id::GuildId;
use rda_store::Expect;

use crate::error::{Error, Result};
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;
use crate::interaction::router::Catalog;
use crate::middleware::{Middleware, Next, point};
use crate::store::Store;

/// Whether a toggleable plugin is on in guilds that never set it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Toggle {
    /// On until a guild turns it off.
    On,
    /// Off until a guild turns it on.
    Off,
}

impl Toggle {
    const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Reads and changes which toggleable plugins are on in which guild.
/// Cheap to clone.
///
/// A plugin is named by its [`Plugin::name`](super::Plugin::name), the
/// same name [`App::name`](super::App::name) gives while it sets up. The
/// name is also what the setting is stored under, so give a toggleable
/// plugin a fixed one with [`Plugin::name`](super::Plugin::name): the
/// default is the type's path, and moving or renaming the type would lose
/// what the guilds chose.
///
/// # The bot's toggles
///
/// A handler of a client with a store takes them as `State<PluginToggles>`.
/// Those know the bot's plugins: [`plugins`](Self::plugins) lists the ones
/// that can be switched, [`is_on`](Self::is_on) knows their defaults, and
/// [`switch`](Self::switch) refuses a name no plugin has. Toggles made with
/// [`new`](Self::new) know only the store; use them outside the bot, such
/// as in a web dashboard on the same store.
///
/// ```
/// use rda::plugin::PluginToggles;
/// use rda::prelude::*;
///
/// /// Turns the music features on or off in this server
/// #[command(guild_only, default_permissions = MANAGE_GUILD)]
/// async fn music(ctx: Ctx, State(toggles): State<PluginToggles>, on: bool) -> Result {
///     toggles.switch("music", ctx.guild_id()?, on).await?;
///     ctx.reply(if on { "Music is on." } else { "Music is off." }).await?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug)]
pub struct PluginToggles {
    store: Store,
    /// The bot's plugins, when made by the client.
    catalog: Option<Arc<Catalog>>,
}

/// A plugin that can be switched off; see [`PluginToggles::plugins`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ToggleablePlugin {
    /// Its [name](super::Plugin::name), by which [`PluginToggles`] switches
    /// it.
    pub name: &'static str,
    /// Its state in guilds that never set it.
    pub default: Toggle,
}

impl PluginToggles {
    /// Toggles kept in `store`.
    pub fn new(store: &Store) -> Self {
        Self {
            store: store.clone(),
            catalog: None,
        }
    }

    /// The toggles of the plugins in `catalog`.
    pub(crate) fn of_bot(store: &Store, catalog: Arc<Catalog>) -> Self {
        Self {
            store: store.clone(),
            catalog: Some(catalog),
        }
    }

    /// The bot's plugins that can be switched off, in the order they were
    /// added; for a settings command that lists them or offers them as
    /// choices.
    ///
    /// Empty for toggles made with [`new`](Self::new), which do not know the
    /// bot; take them as `State<PluginToggles>` instead.
    ///
    /// ```
    /// use rda::plugin::PluginToggles;
    /// use rda::prelude::*;
    ///
    /// /// Shows which features are on in this server
    /// #[command(guild_only)]
    /// async fn features(ctx: Ctx, State(toggles): State<PluginToggles>) -> Result {
    ///     let guild = ctx.guild_id()?;
    ///     let mut lines = Vec::new();
    ///     for plugin in toggles.plugins() {
    ///         let on = toggles.is_on(plugin.name, guild).await?;
    ///         lines.push(format!("{}: {}", plugin.name, if on { "on" } else { "off" }));
    ///     }
    ///     ctx.reply(lines.join("\n")).await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn plugins(&self) -> Vec<ToggleablePlugin> {
        let known = self.catalog.as_ref().map(|catalog| catalog.all_toggles());
        known
            .unwrap_or_default()
            .into_iter()
            .map(|(name, on)| ToggleablePlugin {
                name,
                default: if on { Toggle::On } else { Toggle::Off },
            })
            .collect()
    }

    /// The bot's toggleable plugin `plugin`.
    fn known(&self, plugin: &str) -> Result<ToggleablePlugin> {
        let plugins = self.plugins();
        if let Some(found) = plugins.iter().find(|known| known.name == plugin) {
            return Ok(*found);
        }
        Err(Error::internal(if self.catalog.is_none() {
            format!(
                "`PluginToggles::new` does not know the bot's plugins, so it cannot tell whether \
                 `{plugin}` is one; take the bot's toggles as `State<PluginToggles>`"
            )
        } else {
            let names: Vec<_> = plugins.iter().map(|known| known.name).collect();
            format!(
                "no toggleable plugin is named `{plugin}`; there are: {}",
                if names.is_empty() {
                    "none (a plugin calls `App::toggleable`)".to_owned()
                } else {
                    names.join(", ")
                }
            )
        }))
    }

    /// Whether the bot's plugin `plugin` is on in `guild`: the guild's own
    /// setting, or the plugin's default. Unlike
    /// [`is_enabled`](Self::is_enabled) it needs no default from you.
    ///
    /// Only the plugin's own switch is read: a plugin added by another one
    /// is also off where that one is.
    ///
    /// # Errors
    ///
    /// An internal error when no toggleable plugin of the bot has that name
    /// (or these toggles were made with [`new`](Self::new)), and the
    /// store's error when it cannot be read.
    pub async fn is_on(&self, plugin: &str, guild: GuildId) -> Result<bool> {
        let known = self.known(plugin)?;
        self.is_enabled(known.name, guild, known.default).await
    }

    /// Turns the bot's plugin `plugin` on or off in `guild`, like
    /// [`set`](Self::set), but only when there is one of that name: a
    /// misspelled or renamed one would otherwise be stored and change
    /// nothing.
    ///
    /// # Errors
    ///
    /// An internal error that lists the plugins when no toggleable plugin
    /// of the bot has that name (or these toggles were made with
    /// [`new`](Self::new)), and the store's error when it cannot be written.
    pub async fn switch(&self, plugin: &str, guild: GuildId, on: bool) -> Result<()> {
        let known = self.known(plugin)?;
        self.set(known.name, guild, on).await
    }

    /// Turns `plugin` off for the whole bot, or lets the guilds decide
    /// again: for a feature that must stop at once everywhere, such as when
    /// a service it needs is down.
    ///
    /// While it is off, the plugin is off in every guild whatever the guild
    /// chose, and in direct messages. The guilds' choices are kept and apply
    /// again after `on` is `true`. Like [`set`](Self::set), it takes effect
    /// at once in this process and within the store's cache time in others.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be written.
    pub async fn set_everywhere(&self, plugin: &str, on: bool) -> Result<()> {
        let key = everywhere_key(plugin);
        if on {
            self.remove(&key).await
        } else {
            self.write(&key, false).await
        }
    }

    /// Whether `plugin` is not turned off for the whole bot
    /// ([`set_everywhere`](Self::set_everywhere)).
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be read.
    pub async fn is_on_everywhere(&self, plugin: &str) -> Result<bool> {
        Ok(self.read(&everywhere_key(plugin)).await? != Some(false))
    }

    /// Whether `plugin` is on in `guild`: the guild's own setting, or
    /// `default` when it has none. Off while it is off
    /// [everywhere](Self::set_everywhere).
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be read.
    pub async fn is_enabled(&self, plugin: &str, guild: GuildId, default: Toggle) -> Result<bool> {
        if !self.is_on_everywhere(plugin).await? {
            return Ok(false);
        }
        let own = self.read(&key(plugin, guild)).await?;
        Ok(own.unwrap_or(default.is_on()))
    }

    /// The switch kept under `key`, if one is.
    async fn read(&self, key: &str) -> Result<Option<bool>> {
        if let Some(cached) = self.store.cached(key)
            && let Ok(value) = Arc::downcast::<Option<bool>>(cached.value)
        {
            return Ok(*value);
        }
        let ticket = self.store.ticket();
        let entry = self.store.kv().get(key).await?;
        let version = entry.as_ref().map(|entry| entry.version);
        let stored = entry.map(|entry| entry.value.first() == Some(&b'1'));
        self.store.remember(
            key,
            Arc::new(stored) as Arc<dyn Any + Send + Sync>,
            version,
            ticket,
        );
        Ok(stored)
    }

    /// Turns `plugin` on or off in `guild`. Takes effect at once in this
    /// process; other processes sharing the store see it within the
    /// store's cache time.
    ///
    /// A `plugin` that no toggleable plugin of the client is called is saved
    /// all the same, with a warning in the log: it is most likely misspelled
    /// or missing its [`toggleable`](super::App::toggleable) call, and the
    /// switch then does nothing. In the bot itself,
    /// [`switch`](Self::switch) refuses such a name.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be written.
    pub async fn set(&self, plugin: &str, guild: GuildId, on: bool) -> Result<()> {
        if self.store.is_unknown_toggle(plugin) {
            tracing::warn!(
                plugin,
                "a plugin was turned on or off, but no toggleable plugin has this name; the name \
                 is what `Plugin::name` returns"
            );
        }
        self.write(&key(plugin, guild), on).await
    }

    async fn write(&self, key: &str, on: bool) -> Result<()> {
        let value = if on { b"1".to_vec() } else { b"0".to_vec() };
        let ticket = self.store.ticket();
        let version = self.store.kv().put(key, value, None, Expect::Any).await?;
        self.store.remember(
            key,
            Arc::new(Some(on)) as Arc<dyn Any + Send + Sync>,
            Some(version),
            ticket,
        );
        Ok(())
    }

    /// Removes `guild`'s own setting for `plugin`, so the plugin's
    /// default applies again.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be written.
    pub async fn clear(&self, plugin: &str, guild: GuildId) -> Result<()> {
        self.remove(&key(plugin, guild)).await
    }

    async fn remove(&self, key: &str) -> Result<()> {
        self.store.kv().delete(key, Expect::Any).await?;
        self.store.forget(key);
        Ok(())
    }
}

/// Whether the plugin `P` of the client with the shared values of `ctx` is
/// on in `guild`; see [`Context::plugin_enabled`](crate::context::Context::plugin_enabled).
pub(crate) async fn plugin_enabled<P: super::Plugin>(
    ctx: &(impl crate::context::Context + ?Sized),
    guild: GuildId,
) -> Result<bool> {
    let plugin = std::any::type_name::<P>();
    let toggles = ctx
        .state::<Catalog>()
        .ok()
        .and_then(|catalog| catalog.toggles_of(TypeId::of::<P>()))
        .ok_or_else(|| {
            Error::internal(format!(
                "the plugin `{plugin}` is not part of this bot; add it with `.plugin(..)`"
            ))
        })?;
    if toggles.is_empty() {
        return Err(Error::internal(format!(
            "the plugin `{plugin}` cannot be switched off; call `App::toggleable` in its `build`"
        )));
    }
    let store = ctx.state::<Store>().map_err(|_| needs_store(plugin))?;
    let store = PluginToggles::new(&store.0);
    all_on(&store, &toggles, Some(guild)).await
}

/// The error for the switch of `plugin` in a bot without a store.
fn needs_store(plugin: &str) -> Error {
    Error::internal(format!(
        "the toggleable plugin `{plugin}` needs a store: give the client one with \
         `ClientBuilder::store`"
    ))
}

/// The store key of `plugin`'s switch in `guild`.
fn key(plugin: &str, guild: GuildId) -> String {
    format!("rda:plugin:{plugin}:{}", guild.get())
}

/// The store key of `plugin`'s switch for the whole bot.
fn everywhere_key(plugin: &str) -> String {
    format!("rda:plugin:{plugin}:all")
}

/// Whether every one of `plugins` (name and default) is on in `guild`; only
/// the switch for the whole bot counts without one.
pub(super) async fn all_on(
    toggles: &PluginToggles,
    plugins: &[(&'static str, bool)],
    guild: Option<GuildId>,
) -> Result<bool> {
    for (plugin, default) in plugins {
        let on = match guild {
            Some(guild) => {
                let default = if *default { Toggle::On } else { Toggle::Off };
                toggles.is_enabled(plugin, guild, default).await?
            }
            None => toggles.is_on_everywhere(plugin).await?,
        };
        if !on {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The middleware [`App::toggleable`](super::App::toggleable) adds to the
/// plugin's scope.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Gate {
    pub(crate) plugin: &'static str,
    pub(crate) default: Toggle,
}

impl Gate {
    /// Fails with a user error when the plugin is off in the interaction's
    /// guild. Outside guilds it runs unless it is off everywhere.
    pub(crate) async fn check(&self, ctx: &Ctx) -> Result<()> {
        let store = ctx.state::<Store>().map_err(|_| needs_store(self.plugin))?;
        let toggles = PluginToggles::new(&store.0);
        if !toggles.is_on_everywhere(self.plugin).await? {
            return Err(Error::plugin_unavailable());
        }
        let Ok(guild) = ctx.guild_id() else {
            return Ok(());
        };
        if toggles.is_enabled(self.plugin, guild, self.default).await? {
            Ok(())
        } else {
            Err(Error::plugin_disabled())
        }
    }
}

impl Middleware<point::Command> for Gate {
    async fn call(&self, ctx: Ctx, next: Next<point::Command>) -> Result {
        self.check(&ctx).await?;
        next.run(ctx).await
    }
}

impl Middleware<point::Component> for Gate {
    async fn call(&self, ctx: ComponentCtx, next: Next<point::Component>) -> Result {
        self.check(&ctx).await?;
        next.run(ctx).await
    }
}

impl Middleware<point::Modal> for Gate {
    async fn call(&self, ctx: ModalCtx, next: Next<point::Modal>) -> Result {
        self.check(&ctx).await?;
        next.run(ctx).await
    }
}

impl Middleware<point::Autocomplete> for Gate {
    async fn call(&self, ctx: AutocompleteCtx, next: Next<point::Autocomplete>) -> Result {
        self.check(ctx.ctx()).await?;
        next.run(ctx).await
    }
}

#[cfg(test)]
mod tests {
    use std::any::Any;
    use std::sync::Arc;

    use rda_base::time::Wall;
    use rda_model::id::GuildId;
    use rda_rt::test::TestClock;
    use rda_store::Expect;

    use super::{PluginToggles, Toggle, key};
    use crate::store::Store;

    #[cfg(feature = "gateway")]
    #[test]
    fn a_name_no_toggleable_plugin_has_is_noticed() {
        let store =
            || Store::in_memory_with_clock(Arc::new(TestClock::new(Wall::from_unix_millis(0))));
        let alone = store();
        assert!(!alone.is_unknown_toggle("music"), "no client is known");
        let shared = store();
        let builder =
            crate::client::Client::builder(rda_model::secret::Token::new("test.token").unwrap())
                .store(shared.clone())
                .plugin_fn(|app| {
                    app.toggleable(Toggle::On);
                    Ok(())
                });
        builder.build().unwrap();
        assert!(shared.is_unknown_toggle("music"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_read_does_not_undo_a_newer_set() {
        let store = Store::in_memory_with_clock(Arc::new(TestClock::new(Wall::from_unix_millis(
            1_800_000_000_000,
        ))));
        let toggles = PluginToggles::new(&store);
        let guild = GuildId::new(1).unwrap();
        toggles.set("music", guild, true).await.unwrap();
        store.forget(&key("music", guild));
        // A reader starts and reads `true`, then stalls before caching it.
        let ticket = store.ticket();
        let entry = store.kv().get(&key("music", guild)).await.unwrap().unwrap();
        // Meanwhile the plugin is turned off.
        toggles.set("music", guild, false).await.unwrap();
        // The stalled reader caches what it read.
        store.remember(
            &key("music", guild),
            Arc::new(Some(true)) as Arc<dyn Any + Send + Sync>,
            Some(entry.version),
            ticket,
        );
        assert!(
            !toggles
                .is_enabled("music", guild, Toggle::On)
                .await
                .unwrap()
        );
        // The backend agrees.
        let stored = store.kv().get(&key("music", guild)).await.unwrap().unwrap();
        assert_eq!(stored.value, b"0");
    }

    #[tokio::test(start_paused = true)]
    async fn switches_of_the_released_version_are_read_and_written() {
        // What RDA 0.1.1 stored. A switch that is not read any more turns
        // a plugin back on in the servers that switched it off.
        let store =
            Store::in_memory_with_clock(Arc::new(TestClock::new(Wall::from_unix_millis(0))));
        let toggles = PluginToggles::new(&store);
        for (id, on, released) in [(1, true, &b"1"[..]), (2, false, &b"0"[..])] {
            let guild = GuildId::new(id).unwrap();
            let name = format!("rda:plugin:music:{id}");
            toggles.set("music", guild, on).await.unwrap();
            let written = store.kv().get(&name).await.unwrap().unwrap();
            assert_eq!(written.value, released);

            toggles.clear("music", guild).await.unwrap();
            store
                .kv()
                .put(&name, released.to_vec(), None, Expect::Any)
                .await
                .unwrap();
            let default = if on { Toggle::Off } else { Toggle::On };
            let read = toggles.is_enabled("music", guild, default).await.unwrap();
            assert_eq!(read, on);
        }
    }
}
